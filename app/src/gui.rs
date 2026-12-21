// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! Graphical user interface (egui / eframe), SPEC 4.2 and 4.3.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use eloader_core::bitfile::{BitHeader, Bitstream, normalize_part};
use eloader_core::{DetectedBoard, detect_boards, open_jtag, ops, probe, xilinx};

use crate::VERSION;
use crate::settings::{SLOT_COUNT, Settings, Slot, WindowGeometry};
use crate::theme;

const DETECT_INTERVAL: Duration = Duration::from_millis(1500);
const SLOT_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Verified on Pt V2 100T: 2.9 MB in 0.9 s.
const RAM_FREQ_HZ: u32 = 30_000_000;

/// Start the GUI (blocks until the window is closed).
pub fn run() -> anyhow::Result<()> {
    let settings = Settings::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("eLeMeNt Loader {VERSION}"))
        .with_icon(
            eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/eloader-256.png"))
                .unwrap_or_default(),
        )
        .with_inner_size([820.0, 600.0])
        .with_min_inner_size([600.0, 400.0])
        .with_maximized(settings.window_maximized)
        .with_drag_and_drop(true);
    if let Some(w) = settings.window {
        viewport = viewport.with_inner_size([w.width.max(600.0), w.height.max(400.0)]);
        // Ignore positions far off screen (e.g. a monitor that is no longer connected).
        if w.x > -200.0 && w.y > -200.0 && w.x < 10_000.0 && w.y < 10_000.0 {
            viewport = viewport.with_position([w.x, w.y]);
        }
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "eLeMeNt Loader",
        options,
        Box::new(|cc| Ok(Box::new(LoaderApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}

/// Progress of the running job.
struct ProgressState {
    phase: String,
    fraction: f32,
    phase_start: Instant,
    job_start: Instant,
    done_phases: Vec<String>,
}

/// Bar color per phase (Apple system colors).
fn phase_color(phase: &str, p: &theme::Palette) -> egui::Color32 {
    match phase {
        "Bridge" => p.indigo,
        "Erase" => p.orange,
        "Write" => p.accent,
        "Verify" => p.green,
        "Read" => p.teal,
        _ => p.purple, // RAM
    }
}

/// Messages from background threads to the UI.
enum Msg {
    Log(String),
    Progress(f32, String),
    Finished(Result<String, String>),
}

/// Cached information about a slot file.
#[derive(Default, Clone)]
struct SlotInfo {
    path: String,
    modified: Option<SystemTime>,
    size: u64,
    header: Option<BitHeader>,
    /// USR_ACCESS value written by the bitstream.
    usr_access: Option<u32>,
    /// Build time (USR_ACCESS TIMESTAMP or .bit header date).
    build_time: Option<String>,
    error: Option<String>,
}

struct LoaderApp {
    settings: Settings,
    boards: Arc<Mutex<Vec<DetectedBoard>>>,
    detect_error: Arc<Mutex<Option<String>>>,
    selected_serial: String,
    slot_info: Vec<SlotInfo>,
    last_slot_refresh: Instant,
    slot_rects: Vec<egui::Rect>,
    log: Vec<String>,
    progress: Option<ProgressState>,
    /// Outcome of the last job (shown in the progress area for a while).
    last_result: Option<(bool, String, Instant)>,
    busy: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    /// Ask the detection thread to read IDCODE / design info again (after a job).
    reprobe: Arc<AtomicBool>,
    confirm_erase: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    show_settings: bool,
    show_about: bool,
    applied_style: Option<(bool, f32)>,
    fonts_installed: bool,
    known_boards: Vec<String>,
    last_detect_error: Option<String>,
    /// Window geometry changed and not yet saved (debounced).
    geometry_dirty_since: Option<Instant>,
}

impl LoaderApp {
    fn new(cc: &eframe::CreationContext<'_>) -> LoaderApp {
        let settings = Settings::load();
        let (tx, rx) = channel();
        let app = LoaderApp {
            selected_serial: settings.last_board_serial.clone(),
            settings,
            boards: Arc::new(Mutex::new(Vec::new())),
            detect_error: Arc::new(Mutex::new(None)),
            slot_info: vec![SlotInfo::default(); SLOT_COUNT],
            last_slot_refresh: Instant::now() - SLOT_REFRESH_INTERVAL,
            slot_rects: vec![egui::Rect::NOTHING; SLOT_COUNT],
            log: vec![format!("eLeMeNt Loader {VERSION}")],
            progress: None,
            last_result: None,
            busy: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            reprobe: Arc::new(AtomicBool::new(false)),
            confirm_erase: false,
            tx,
            rx,
            show_settings: false,
            show_about: false,
            applied_style: None,
            fonts_installed: false,
            known_boards: Vec::new(),
            last_detect_error: None,
            geometry_dirty_since: None,
        };
        app.start_detection(cc.egui_ctx.clone());
        app
    }

    /// Background thread that polls for boards (paused while an operation runs).
    fn start_detection(&self, ctx: egui::Context) {
        let boards = self.boards.clone();
        let error = self.detect_error.clone();
        let busy = self.busy.clone();
        let reprobe = self.reprobe.clone();
        std::thread::spawn(move || {
            let mut manufacturers: HashMap<String, Option<String>> = HashMap::new();
            let mut idcodes: HashMap<String, Result<(u32, Option<xilinx::DesignInfo>), String>> =
                HashMap::new();
            let mut last_keys: Vec<String> = Vec::new();
            loop {
                if !busy.load(Ordering::Relaxed) {
                    match detect_boards(false) {
                        Ok(mut found) => {
                            // Read the EEPROM (manufacturer) only for newly connected boards.
                            let keys: Vec<String> = found
                                .iter()
                                .map(|b| format!("{}|{}", b.serial, b.description))
                                .collect();
                            if keys.iter().any(|k| !manufacturers.contains_key(k))
                                && let Ok(full) = detect_boards(true)
                            {
                                for b in &full {
                                    manufacturers.insert(
                                        format!("{}|{}", b.serial, b.description),
                                        b.manufacturer.clone(),
                                    );
                                }
                            }
                            // Forget boards that were unplugged, so they are probed again on reconnect.
                            manufacturers.retain(|k, _| keys.contains(k));
                            idcodes.retain(|k, _| keys.contains(k));
                            if reprobe.swap(false, Ordering::Relaxed) {
                                idcodes.clear();
                            }
                            for (b, k) in found.iter_mut().zip(&keys) {
                                b.manufacturer = manufacturers.get(k).cloned().flatten();
                                // Read the real FPGA IDCODE once per connection.
                                if !idcodes.contains_key(k)
                                    && !b.in_use
                                    && !busy.load(Ordering::Relaxed)
                                {
                                    let result = probe(b).map_err(|e| e.to_string());
                                    idcodes.insert(k.clone(), result);
                                    ctx.request_repaint();
                                }
                                match idcodes.get(k) {
                                    Some(Ok((id, design))) => {
                                        b.jtag_idcode = Some(Ok(*id));
                                        b.design = *design;
                                    }
                                    Some(Err(e)) => b.jtag_idcode = Some(Err(e.clone())),
                                    None => {}
                                }
                            }
                            *error.lock().unwrap() = None;
                            if keys != last_keys {
                                last_keys = keys;
                                ctx.request_repaint();
                            }
                            *boards.lock().unwrap() = found;
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            let mut current = error.lock().unwrap();
                            if current.as_deref() != Some(msg.as_str()) {
                                *current = Some(msg);
                                ctx.request_repaint();
                            }
                            boards.lock().unwrap().clear();
                        }
                    }
                }
                std::thread::sleep(DETECT_INTERVAL);
            }
        });
    }

    fn selected_board(&self) -> Option<DetectedBoard> {
        let boards = self.boards.lock().unwrap();
        boards
            .iter()
            .find(|b| b.key() == self.selected_serial)
            .or_else(|| boards.first())
            .cloned()
    }

    fn refresh_slot_info(&mut self, force: bool) {
        if !force && self.last_slot_refresh.elapsed() < SLOT_REFRESH_INTERVAL {
            return;
        }
        self.last_slot_refresh = Instant::now();
        for (slot, info) in self.settings.slots.iter().zip(self.slot_info.iter_mut()) {
            if slot.path.is_empty() {
                *info = SlotInfo::default();
                continue;
            }
            let meta = std::fs::metadata(&slot.path);
            let modified = meta.as_ref().ok().and_then(|m| m.modified().ok());
            if info.path == slot.path && info.modified == modified && modified.is_some() {
                continue;
            }
            *info = SlotInfo {
                path: slot.path.clone(),
                modified,
                ..Default::default()
            };
            match meta {
                Err(e) => info.error = Some(format!("file not accessible: {e}")),
                Ok(m) => {
                    info.size = m.len();
                    match Bitstream::load(Path::new(&slot.path)) {
                        Ok(b) => {
                            info.usr_access = b.usr_access();
                            info.build_time = b.build_time();
                            info.header = b.header;
                        }
                        Err(e) => info.error = Some(e.to_string()),
                    }
                }
            }
        }
    }

    /// Log boards appearing / disappearing and detection errors.
    fn log_board_changes(&mut self) {
        let boards = self.boards.lock().unwrap().clone();
        let current: Vec<String> = boards
            .iter()
            .map(|b| {
                format!(
                    "{} / {} / {} ({})",
                    b.manufacturer.as_deref().unwrap_or("–"),
                    b.description,
                    b.serial,
                    b.board_name()
                )
            })
            .collect();
        for c in &current {
            if !self.known_boards.contains(c) {
                self.log.push(format!("Board connected: {c}"));
            }
        }
        for k in &self.known_boards {
            if !current.contains(k) {
                self.log.push(format!("Board disconnected: {k}"));
            }
        }
        self.known_boards = current;
        let error = self.detect_error.lock().unwrap().clone();
        if error != self.last_detect_error {
            if let Some(e) = &error {
                self.log.push(format!("Board detection: {e}"));
            }
            self.last_detect_error = error;
        }
    }

    /// Track window size / position and save it one second after the last change.
    fn track_window_geometry(&mut self, ctx: &egui::Context) {
        let (inner, outer, maximized) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.outer_rect, v.maximized.unwrap_or(false))
        });
        let zoom = ctx.zoom_factor();
        let geometry = match (inner, outer) {
            (Some(inner), Some(outer)) if !maximized => Some(WindowGeometry {
                x: outer.min.x * zoom,
                y: outer.min.y * zoom,
                width: inner.width() * zoom,
                height: inner.height() * zoom,
            }),
            _ => self.settings.window,
        };
        if geometry != self.settings.window || maximized != self.settings.window_maximized {
            self.settings.window = geometry;
            self.settings.window_maximized = maximized;
            self.geometry_dirty_since = Some(Instant::now());
        }
        if self
            .geometry_dirty_since
            .is_some_and(|t| t.elapsed() > Duration::from_secs(1))
        {
            self.geometry_dirty_since = None;
            self.save_settings();
        }
    }

    fn save_settings(&mut self) {
        self.settings.last_board_serial = self.selected_serial.clone();
        if let Err(e) = self.settings.save() {
            self.log.push(format!("Cannot save settings: {e}"));
        }
    }

    fn apply_style(&mut self, ctx: &egui::Context) {
        let wanted = (self.settings.dark_theme, self.settings.ui_scale);
        if self.applied_style != Some(wanted) {
            theme::apply(ctx, wanted.0, wanted.1, &mut self.fonts_installed);
            self.applied_style = Some(wanted);
        }
    }

    fn poll_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Log(line) => self.log.push(line),
                Msg::Progress(f, label) => {
                    let now = Instant::now();
                    let state = self.progress.get_or_insert_with(|| ProgressState {
                        phase: label.clone(),
                        fraction: 0.0,
                        phase_start: now,
                        job_start: now,
                        done_phases: Vec::new(),
                    });
                    if state.phase != label {
                        let finished = std::mem::replace(&mut state.phase, label);
                        state.done_phases.push(finished);
                        state.phase_start = now;
                    }
                    state.fraction = f.clamp(0.0, 1.0);
                }
                Msg::Finished(result) => {
                    self.progress = None;
                    self.busy.store(false, Ordering::Relaxed);
                    self.reprobe.store(true, Ordering::Relaxed);
                    match result {
                        Ok(text) => {
                            self.last_result = Some((true, text.clone(), Instant::now()));
                            self.log.push(text);
                        }
                        Err(e) => {
                            self.last_result =
                                Some((false, format!("Failed: {e}"), Instant::now()));
                            self.log.push(format!("Error: {e}"));
                        }
                    }
                }
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let (dropped, pos) = ctx.input(|i| (i.raw.dropped_files.clone(), i.pointer.hover_pos()));
        let Some(file) = dropped.first().map(|f| f.path().to_path_buf()) else {
            return;
        };
        // Drop onto a slot row, otherwise into the selected slot.
        let index = pos
            .and_then(|p| self.slot_rects.iter().position(|r| r.contains(p)))
            .unwrap_or(self.settings.selected_slot);
        self.set_slot_file(index, file);
    }

    fn set_slot_file(&mut self, index: usize, path: PathBuf) {
        self.settings.slots[index].path = path.display().to_string();
        self.settings.selected_slot = index;
        self.log
            .push(format!("Slot {}: {}", index + 1, path.display()));
        self.save_settings();
        self.refresh_slot_info(true);
    }

    // ------------------------------------------------------------------ operations

    fn start_program_ram(&mut self) {
        let Some(board) = self.selected_board() else {
            self.log.push("No board selected.".into());
            return;
        };
        let slot = self.settings.slots[self.settings.selected_slot].clone();
        if slot.path.is_empty() {
            self.log.push("The selected slot is empty.".into());
            return;
        }
        self.busy.store(true, Ordering::Relaxed);
        self.last_result = None;
        self.progress = None;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = program_ram_job(&board, &slot, &tx).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Finished(result));
        });
    }

    /// Run a flash job (bridge based) in a background thread.
    fn start_flash_job(&mut self, kind: FlashJob) {
        let Some(board) = self.selected_board() else {
            self.log.push("No board selected.".into());
            return;
        };
        let slot = self.settings.slots[self.settings.selected_slot].clone();
        let needs_slot = matches!(kind, FlashJob::Program | FlashJob::Verify);
        if needs_slot && slot.path.is_empty() {
            self.log.push("The selected slot is empty.".into());
            return;
        }
        let options = ops::FlashOptions {
            verify: self.settings.verify_after_programming,
            erase_all: self.settings.erase_whole_flash,
        };
        let max_hz = self.settings.flash_speed_mhz.clamp(1, 30) * 1_000_000;
        self.busy.store(true, Ordering::Relaxed);
        self.last_result = None;
        self.progress = None;
        self.cancel.store(false, Ordering::Relaxed);
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        std::thread::spawn(move || {
            let result = flash_job(kind, &board, &slot, options, max_hz, &tx, &cancel)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Finished(result));
        });
    }

    // ------------------------------------------------------------------ UI parts

    fn ui_top_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("eLeMeNt Loader")
                    .size(20.0)
                    .family(theme::semibold()),
            );
            ui.label(egui::RichText::new(VERSION).color(p.secondary));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new("About").frame(false)).clicked() {
                    self.show_about = true;
                }
                if ui.add(egui::Button::new("Settings").frame(false)).clicked() {
                    self.show_settings = true;
                }
            });
        });
    }

    fn ui_boards(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        theme::section(ui, "Boards");
        let boards = self.boards.lock().unwrap().clone();
        if let Some(e) = self.detect_error.lock().unwrap().clone() {
            theme::card(false, &p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(p.red, e);
            });
            return;
        }
        if boards.is_empty() {
            theme::card(false, &p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new("No board connected").color(p.secondary));
            });
            return;
        }
        if !boards.iter().any(|b| b.key() == self.selected_serial) {
            self.selected_serial = boards[0].key();
        }
        let row_layout = egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true);
        ui.with_layout(row_layout, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
            for (i, b) in boards.iter().enumerate() {
                let selected = b.key() == self.selected_serial;
                if board_card(ui, i, b, selected).clicked() && !selected {
                    self.selected_serial = b.key();
                    self.save_settings();
                }
            }
        });
    }

    /// Programming card: target, action buttons, options, progress and status.
    fn ui_programming(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        theme::section(ui, "Programming");
        let busy = self.busy.load(Ordering::Relaxed);
        let board = self.selected_board();
        let has_board = board.is_some();
        let slot_index = self.settings.selected_slot;
        let slot = self.settings.slots[slot_index].clone();
        let has_file = !slot.path.is_empty();
        let has_nor = board
            .as_ref()
            .and_then(|b| b.board)
            .is_some_and(|b| b.nor_flash);
        theme::card(false, &p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Target: which file goes to which board.
            ui.horizontal(|ui| {
                let file = if has_file {
                    let name = Path::new(&slot.path)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if slot.name.is_empty() {
                        name
                    } else {
                        format!("{} ({name})", slot.name)
                    }
                } else {
                    "empty".into()
                };
                ui.label(
                    egui::RichText::new(format!("Slot {}", slot_index + 1)).color(p.secondary),
                );
                ui.label(egui::RichText::new(file).family(theme::semibold()));
                ui.label(egui::RichText::new("→").color(p.secondary));
                ui.label(
                    egui::RichText::new(
                        board
                            .as_ref()
                            .map(|b| b.board_name().to_string())
                            .unwrap_or("no board".into()),
                    )
                    .family(theme::semibold()),
                );
            });
            ui.horizontal_wrapped(|ui| {
                let ready = !busy && has_board && has_file;
                if ui
                    .add_enabled(ready, theme::primary("Program Flash", &p))
                    .on_hover_text(
                        "Write the selected slot into the configuration flash (persistent)",
                    )
                    .clicked()
                {
                    self.start_flash_job(FlashJob::Program);
                }
                if ui
                    .add_enabled(ready, theme::secondary("Program RAM"))
                    .on_hover_text("Load the selected slot into the FPGA (volatile)")
                    .clicked()
                {
                    self.start_program_ram();
                }
                if ui
                    .add_enabled(ready, theme::secondary("Verify"))
                    .on_hover_text("Compare the flash content with the selected slot")
                    .clicked()
                {
                    self.start_flash_job(FlashJob::Verify);
                }
                if ui
                    .add_enabled(!busy && has_board, theme::destructive("Erase", &p))
                    .on_hover_text("Erase the whole configuration flash")
                    .clicked()
                {
                    self.confirm_erase = true;
                }
                if has_nor {
                    ui.separator();
                    if ui
                        .add_enabled(!busy, theme::secondary("Read"))
                        .on_hover_text(
                            "Parallel flash (FLASH1): read it whole into a new file\n\
                             RCX_<serial>_flash2_<date>.bin next to eloader",
                        )
                        .clicked()
                    {
                        self.start_flash_job(FlashJob::NorRead);
                    }
                    if ui
                        .add_enabled(!busy, theme::secondary("Write"))
                        .on_hover_text(
                            "Parallel flash (FLASH1): erase it, write a file and verify\n\
                             (bytes in little-endian word order)",
                        )
                        .clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .set_title("Write file into the parallel flash")
                            .set_directory(exe_dir())
                            .pick_file()
                    {
                        self.start_flash_job(FlashJob::NorWrite(path));
                    }
                }
                if busy && ui.add(theme::secondary("Cancel")).clicked() {
                    self.cancel.store(true, Ordering::Relaxed);
                }
                ui.add_space(8.0);
                if ui
                    .checkbox(
                        &mut self.settings.verify_after_programming,
                        "Verify after programming",
                    )
                    .changed()
                {
                    self.save_settings();
                }
                if self.settings.erase_whole_flash {
                    theme::pill(ui, "Whole flash is erased before programming", p.orange);
                }
            });
            self.ui_progress(ui, busy);
        });
    }

    fn ui_slots(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        theme::section(ui, "File slots");
        let board = self.selected_board();
        let mut browse: Option<usize> = None;
        let mut changed = false;
        const BUTTONS_WIDTH: f32 = 180.0;
        theme::card(false, &p)
            .inner_margin(egui::Margin::symmetric(4, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for i in 0..SLOT_COUNT {
                    if i > 0 {
                        // Hairline separator, inset like a macOS grouped list.
                        let r = ui.available_rect_before_wrap();
                        ui.painter().hline(
                            (r.left() + 44.0)..=(r.right() - 8.0),
                            r.top() - 4.0,
                            egui::Stroke::new(1.0, p.separator),
                        );
                    }
                    // Click anywhere on the row selects the slot. The background is registered
                    // before the row content (with last frame's rectangle), so the buttons and
                    // the name field on top of it keep receiving their own clicks.
                    if self.slot_rects[i].is_positive()
                        && ui
                            .interact(
                                self.slot_rects[i],
                                ui.scope_id().with(("slot_row", i)),
                                egui::Sense::click(),
                            )
                            .clicked()
                        && self.settings.selected_slot != i
                    {
                        self.settings.selected_slot = i;
                        changed = true;
                    }
                    let selected = self.settings.selected_slot == i;
                    let fill = if selected {
                        p.accent.gamma_multiply(0.12)
                    } else {
                        egui::Color32::TRANSPARENT
                    };
                    let row = egui::Frame::new()
                        .fill(fill)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if ui
                                    .radio_value(&mut self.settings.selected_slot, i, "")
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.label(
                                    egui::RichText::new(format!("{}", i + 1))
                                        .color(if selected { p.accent } else { p.secondary })
                                        .family(theme::semibold()),
                                );
                                let slot: &mut Slot = &mut self.settings.slots[i];
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(&mut slot.name)
                                            .hint_text("Name")
                                            .desired_width(140.0),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                let width = (ui.available_width() - BUTTONS_WIDTH).max(200.0);
                                ui.allocate_ui_with_layout(
                                    egui::vec2(width, ui.spacing().interact_size.y),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.set_width(width);
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        slot_details(
                                            ui,
                                            &p,
                                            slot,
                                            &self.slot_info[i],
                                            board.as_ref(),
                                        );
                                    },
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add_enabled(
                                                !slot.path.is_empty(),
                                                egui::Button::new("Clear")
                                                    .corner_radius(egui::CornerRadius::same(8)),
                                            )
                                            .clicked()
                                        {
                                            *slot = Slot::default();
                                            changed = true;
                                        }
                                        if ui
                                            .add(
                                                egui::Button::new("Browse…")
                                                    .corner_radius(egui::CornerRadius::same(8)),
                                            )
                                            .clicked()
                                        {
                                            browse = Some(i);
                                        }
                                    },
                                );
                            });
                        });
                    self.slot_rects[i] = row.response.rect;
                }
            });
        if let Some(i) = browse {
            let mut dialog = rfd::FileDialog::new().add_filter("Bitstream", &["bit", "bin"]);
            if let Some(dir) = Path::new(&self.settings.slots[i].path).parent() {
                dialog = dialog.set_directory(dir);
            }
            if let Some(path) = dialog.pick_file() {
                self.set_slot_file(i, path);
            }
        }
        if changed {
            self.save_settings();
            self.refresh_slot_info(true);
        }
    }

    /// Progress "thermometer": phase steps, percentage / ETA, rounded bar and status line.
    fn ui_progress(&mut self, ui: &mut egui::Ui, busy: bool) {
        const BAR_HEIGHT: f32 = 10.0;
        let p = theme::pal(ui);
        ui.spacing_mut().item_spacing.y = 3.0;
        let status = self.log.last().cloned().unwrap_or_default();
        if let Some(prog) = &self.progress {
            let color = phase_color(&prog.phase, &p);
            ui.horizontal(|ui| {
                for done in &prog.done_phases {
                    ui.label(egui::RichText::new(format!("✓ {done}")).color(p.green));
                    ui.label(egui::RichText::new("›").color(p.secondary));
                }
                ui.label(
                    egui::RichText::new(&prog.phase)
                        .family(theme::semibold())
                        .color(color),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let phase_elapsed = prog.phase_start.elapsed().as_secs_f32();
                    let eta = if prog.fraction > 0.02 {
                        let remaining = phase_elapsed / prog.fraction * (1.0 - prog.fraction);
                        format!(" · {:.0} s left", remaining.ceil())
                    } else {
                        String::new()
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "{eta} · {:.0} s total",
                            prog.job_start.elapsed().as_secs_f32()
                        ))
                        .color(p.secondary),
                    );
                    ui.label(
                        egui::RichText::new(format!("{:.0} %", prog.fraction * 100.0))
                            .family(theme::semibold())
                            .size(16.0),
                    );
                });
            });
            theme::progress_bar(ui, prog.fraction, color, BAR_HEIGHT);
            ui.label(egui::RichText::new(status.trim()).color(p.secondary));
        } else if busy {
            ui.label(egui::RichText::new("Working…").family(theme::semibold()));
            theme::progress_bar(ui, 0.0, p.accent, BAR_HEIGHT);
            ui.label(egui::RichText::new(status.trim()).color(p.secondary));
        } else if let Some((ok, text, _)) = &self.last_result {
            let color = if *ok { p.green } else { p.red };
            ui.label(
                egui::RichText::new(if *ok { "✓ Done" } else { "× Failed" })
                    .family(theme::semibold())
                    .color(color),
            );
            theme::progress_bar(ui, 1.0, color, BAR_HEIGHT);
            ui.label(egui::RichText::new(text).color(p.secondary));
        } else {
            ui.label(egui::RichText::new("Ready").family(theme::semibold()));
            theme::progress_bar(ui, 0.0, p.accent, BAR_HEIGHT);
            ui.label(
                egui::RichText::new("Select a board and a slot, then choose an action.")
                    .color(p.secondary),
            );
        }
    }

    fn ui_log(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("LOG").size(11.5).color(p.secondary));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new("Copy").frame(false)).clicked() {
                    ui.ctx().copy_text(self.log.join("\n"));
                }
                if ui.add(egui::Button::new("Clear").frame(false)).clicked() {
                    self.log.clear();
                }
            });
        });
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for line in &self.log {
                    ui.label(
                        egui::RichText::new(line)
                            .monospace()
                            .size(12.0)
                            .color(p.secondary),
                    );
                }
            });
    }

    fn ui_windows(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let mut changed = false;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                changed |= ui
                    .checkbox(&mut self.settings.dark_theme, "Dark theme")
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.settings.erase_whole_flash,
                        "Erase whole flash before programming",
                    )
                    .on_hover_text(
                        "Uses Chip Erase instead of erasing only the bitstream area.\n\
                     Faster on SST26 flash, slower on most others.\n\
                     WARNING: also erases any data stored after the bitstream.",
                    )
                    .changed();
                ui.horizontal(|ui| {
                    ui.label("Flash JTAG speed").on_hover_text(
                        "Upper limit of the JTAG clock for flash programming,\n\
                             verify and erase. Use a lower speed if programming\n\
                             fails with USB errors (FT_IO_ERROR).",
                    );
                    for mhz in [30u32, 15, 10] {
                        changed |= ui
                            .selectable_value(
                                &mut self.settings.flash_speed_mhz,
                                mhz,
                                format!("{mhz} MHz"),
                            )
                            .changed();
                    }
                });
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.settings.ui_scale, 0.75..=2.0)
                            .text("UI scale")
                            .step_by(0.05),
                    )
                    .changed();
                if let Some(p) = Settings::path() {
                    ui.weak(format!("Settings file: {}", p.display()));
                }
            });
        self.show_settings = open;
        if changed {
            self.save_settings();
        }

        if self.confirm_erase {
            let mut erase = false;
            let mut close = false;
            egui::Window::new("Erase flash")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    let name = self.selected_board().map(|b| b.board_name().to_string()).unwrap_or_default();
                    ui.label(format!("Erase the whole configuration flash of {name}?"));
                    ui.label("The FPGA will not load any design at power-up until it is programmed again.");
                    ui.horizontal(|ui| {
                        if ui.button("Erase").clicked() {
                            erase = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            if erase {
                self.confirm_erase = false;
                self.start_flash_job(FlashJob::Erase);
            } else if close {
                self.confirm_erase = false;
            }
        }

        let mut open = self.show_about;
        egui::Window::new("About")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.heading(format!("eLeMeNt Loader {VERSION}"));
                ui.label("Loader for eLeMeNt and Alchitry boards.");
                ui.add_space(6.0);
                egui::Grid::new("about")
                    .num_columns(2)
                    .spacing([12.0, 4.0])
                    .show(ui, |ui| {
                        ui.weak("Author");
                        ui.label("Jan Kucera / LMN128");
                        ui.end_row();
                        ui.weak("Licence");
                        ui.label("GPL-3.0-only, with an additional permission for FTDI D2XX");
                        ui.end_row();
                        ui.weak("Source");
                        ui.hyperlink("https://github.com/LMN128/eLoader");
                        ui.end_row();
                    });
                ui.add_space(6.0);
                ui.weak(
                    "Based on ideas and data from Alchitry Loader / Alchitry Labs (© Alchitry).",
                );
            });
        self.show_about = open;
    }
}

impl eframe::App for LoaderApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_style(ctx);
        self.poll_messages();
        self.log_board_changes();
        self.track_window_geometry(ctx);
        self.refresh_slot_info(false);
        self.handle_dropped_files(ctx);
        if self.busy.load(Ordering::Relaxed) {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let p = theme::pal(ui);
        egui::Panel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(p.window)
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ui, |ui| self.ui_top_bar(ui));
        egui::Panel::bottom("log")
            .resizable(true)
            .default_size(90.0)
            .frame(
                egui::Frame::new()
                    .fill(p.card)
                    .stroke(egui::Stroke::new(1.0, p.separator))
                    .inner_margin(egui::Margin::symmetric(16, 4)),
            )
            .show(ui, |ui| self.ui_log(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.window)
                    .inner_margin(egui::Margin::symmetric(16, 2)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.ui_boards(ui);
                        ui.add_space(2.0);
                        self.ui_programming(ui);
                        ui.add_space(2.0);
                        self.ui_slots(ui);
                        ui.add_space(12.0);
                    });
            });
        let ctx = ui.ctx().clone();
        self.ui_windows(&ctx);
    }
}

impl Drop for LoaderApp {
    fn drop(&mut self) {
        // Final save (window geometry may still be pending).
        let _ = self.settings.save();
    }
}

#[derive(Clone, PartialEq, Eq)]
enum FlashJob {
    Program,
    Verify,
    Erase,
    /// Read the RetroCoreX parallel flash into a new file next to the executable.
    NorRead,
    /// Write a file into the RetroCoreX parallel flash.
    NorWrite(PathBuf),
}

/// Background job: program / verify / erase the configuration flash.
fn flash_job(
    kind: FlashJob,
    board: &DetectedBoard,
    slot: &Slot,
    options: ops::FlashOptions,
    max_hz: u32,
    tx: &Sender<Msg>,
    cancel: &AtomicBool,
) -> anyhow::Result<String> {
    let send_log = |s: String| {
        let _ = tx.send(Msg::Log(format!("  {s}")));
    };
    let mut log = send_log;
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut progress = |phase: eloader_core::flash::Phase, done: usize, total: usize| {
        if last.elapsed() > Duration::from_millis(50) || done >= total {
            last = Instant::now();
            let f = if total == 0 {
                0.0
            } else {
                done as f32 / total as f32
            };
            let _ = tx.send(Msg::Progress(f, phase.label().into()));
        }
    };
    let start = Instant::now();
    let mut job = ops::Job {
        log: &mut log,
        progress: &mut progress,
        cancel,
        max_freq_hz: max_hz,
    };
    let what = match kind {
        FlashJob::Program | FlashJob::Verify => {
            let bitstream = Bitstream::load(Path::new(&slot.path))?;
            let _ = tx.send(Msg::Log(format!(
                "{} flash: {} ({} / {})",
                if kind == FlashJob::Program {
                    "Program"
                } else {
                    "Verify"
                },
                slot.path,
                board.board_name(),
                board.serial
            )));
            if let (Some(h), Some(b)) = (&bitstream.header, board.board)
                && bitstream.part_matches(b.fpga) == Some(false)
            {
                anyhow::bail!("bitstream is for {}, but the board has {}", h.part, b.fpga);
            }
            if kind == FlashJob::Program {
                ops::program_flash(board, &bitstream.data, options, &mut job)?;
                "Flash programmed".to_string()
            } else {
                ops::verify_flash(board, &bitstream.data, &mut job)?;
                "Flash verified".to_string()
            }
        }
        FlashJob::Erase => {
            let _ = tx.send(Msg::Log(format!(
                "Erase flash: {} / {}",
                board.board_name(),
                board.serial
            )));
            ops::erase_flash(board, &mut job)?;
            "Flash erased".to_string()
        }
        FlashJob::NorRead => {
            let _ = tx.send(Msg::Log(format!(
                "Read parallel flash: {} / {}",
                board.board_name(),
                board.serial
            )));
            let data = ops::read_nor(board, &mut job)?;
            let path = nor_file_path(&board.serial)?;
            std::fs::write(&path, &data)
                .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", path.display()))?;
            format!("Parallel flash saved to {}", path.display())
        }
        FlashJob::NorWrite(path) => {
            let _ = tx.send(Msg::Log(format!(
                "Write parallel flash: {} ({} / {})",
                path.display(),
                board.board_name(),
                board.serial
            )));
            let data = std::fs::read(&path)
                .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", path.display()))?;
            ops::write_nor(board, &data, true, &mut job)?;
            "Parallel flash written and verified".to_string()
        }
    };
    Ok(format!("{what} in {:.1} s.", start.elapsed().as_secs_f64()))
}

/// Folder of the executable (where parallel flash images are stored).
fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// New file name for a parallel flash image: `RCX_<serial>_flash2_<YYYYMMDD-HHMMSS>.bin`
/// (UTC time) next to the executable.
fn nor_file_path(serial: &str) -> anyhow::Result<PathBuf> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let serial: String = serial
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    Ok(exe_dir().join(format!(
        "RCX_{serial}_flash2_{year:04}{month:02}{day:02}-{:02}{:02}{:02}.bin",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )))
}

/// Background job: program the FPGA RAM from a slot.
fn program_ram_job(board: &DetectedBoard, slot: &Slot, tx: &Sender<Msg>) -> anyhow::Result<String> {
    let log = |s: String| {
        let _ = tx.send(Msg::Log(s));
    };
    let bitstream = Bitstream::load(Path::new(&slot.path))?;
    log(format!("Program RAM: {}", slot.path));
    if let Some(h) = &bitstream.header {
        log(format!(
            "  design {} · part {} · built {} {}",
            h.design, h.part, h.date, h.time
        ));
    }
    log(format!(
        "  board {} ({} / {})",
        board.board_name(),
        board.description,
        board.serial
    ));

    let mut jtag = open_jtag(board, RAM_FREQ_HZ)?;
    let identity = ops::check_idcode(&mut jtag, board)?;
    log(format!(
        "  IDCODE {:08X} ({})",
        identity.idcode, identity.part
    ));
    ops::check_bitstream_part(&bitstream, board, identity)?;

    let total = bitstream.data.len().max(1);
    let start = Instant::now();
    let mut last = Instant::now();
    xilinx::program_ram(&mut jtag, &bitstream.data, |n| {
        if last.elapsed() > Duration::from_millis(50) || n == total {
            last = Instant::now();
            let _ = tx.send(Msg::Progress(n as f32 / total as f32, "RAM".into()));
        }
    })?;
    Ok(format!(
        "FPGA configured (DONE) in {:.1} s at {:.1} MHz JTAG.",
        start.elapsed().as_secs_f64(),
        jtag.frequency() as f64 / 1e6
    ))
}

/// One board as a clickable card with labelled rows.
fn board_card(
    ui: &mut egui::Ui,
    index: usize,
    b: &DetectedBoard,
    selected: bool,
) -> egui::Response {
    let p = theme::pal(ui);
    let visuals = ui.visuals().clone();
    let inner = theme::card(selected, &p).show(ui, |ui| {
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_width(300.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(b.board_name())
                        .size(16.0)
                        .family(theme::semibold()),
                );
                if selected {
                    theme::pill(ui, "Selected", p.accent);
                }
                if b.in_use {
                    theme::pill(ui, "In use", p.orange);
                }
            });

            egui::Grid::new(("board_card", index))
                .num_columns(2)
                .spacing([12.0, 1.0])
                .show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, label: &str, value: &str| {
                        ui.label(egui::RichText::new(label).color(p.secondary));
                        ui.label(value);
                        ui.end_row();
                    };
                    row(ui, "Manufacturer", b.manufacturer.as_deref().unwrap_or("–"));
                    row(ui, "Product", &b.description);
                    row(
                        ui,
                        "Serial number",
                        if b.serial.is_empty() {
                            "–"
                        } else {
                            &b.serial
                        },
                    );
                    row(
                        ui,
                        "FPGA",
                        b.board.map(|x| x.fpga).unwrap_or("unknown board"),
                    );
                    ui.label(egui::RichText::new("Detected").color(p.secondary));
                    match &b.jtag_idcode {
                        None => {
                            ui.label(
                                egui::RichText::new(if b.in_use {
                                    "not read (in use)"
                                } else {
                                    "reading…"
                                })
                                .color(p.secondary),
                            );
                        }
                        Some(Err(e)) => {
                            ui.colored_label(p.red, format!("JTAG error: {e}"));
                        }
                        Some(Ok(id)) => {
                            ui.horizontal(|ui| {
                                ui.label(format!("{} · {id:08X}", xilinx::part_name(*id)));
                                match b.board {
                                    Some(expected)
                                        if xilinx::idcode_matches(*id, expected.idcode) =>
                                    {
                                        ui.label(egui::RichText::new("✓").color(p.green))
                                            .on_hover_text("IDCODE matches the board");
                                    }
                                    Some(expected) => {
                                        ui.colored_label(
                                            p.red,
                                            format!(
                                                "× expected {}",
                                                xilinx::part_name(expected.idcode)
                                            ),
                                        );
                                    }
                                    None => {}
                                }
                            });
                        }
                    }
                    ui.end_row();
                    if b.jtag_idcode.as_ref().is_some_and(|r| r.is_ok()) {
                        ui.label(egui::RichText::new("Design").color(p.secondary));
                        design_row(ui, b.design.as_ref(), &visuals);
                        ui.end_row();
                    }
                });
        });
    });
    ui.interact(
        inner.response.rect,
        ui.scope_id().with(("board_card_click", index)),
        egui::Sense::click(),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// File name, build date and details of a slot.
fn slot_details(
    ui: &mut egui::Ui,
    p: &theme::Palette,
    slot: &Slot,
    info: &SlotInfo,
    board: Option<&DetectedBoard>,
) {
    if slot.path.is_empty() {
        ui.label(
            egui::RichText::new("Empty – browse or drop a .bit / .bin file").color(p.secondary),
        );
        return;
    }
    let file_name = Path::new(&slot.path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| slot.path.clone());
    // One line: file name, status pills, details.
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(file_name).family(theme::semibold()))
            .on_hover_text(&slot.path);
        let running = board
            .and_then(|b| b.design)
            .is_some_and(|d| d.done && Some(d.usr_access) == info.usr_access);
        if running {
            theme::pill(ui, "Running", p.green);
        }
        if let (Some(h), Some(b)) = (&info.header, board.and_then(|b| b.board))
            && normalize_part(&h.part) != normalize_part(b.fpga)
        {
            ui.label(egui::RichText::new("⚠").color(p.orange))
                .on_hover_text(format!(
                    "Part {} does not match {} ({})",
                    h.part, b.name, b.fpga
                ));
        }
        if let Some(e) = &info.error {
            ui.add(egui::Label::new(egui::RichText::new(e).color(p.red)).truncate());
            return;
        }
        let mut details = match &info.build_time {
            Some(t) => format!("Built {t}"),
            None => "Build date unknown".into(),
        };
        details.push_str(&format!(" · {}", format_size(info.size)));
        if let Some(m) = info.modified {
            details.push_str(&format!(" · {}", format_time(m)));
        }
        if let Some(h) = &info.header {
            details.push_str(&format!(" · {}", h.part));
        }
        ui.add(egui::Label::new(egui::RichText::new(details).color(p.secondary)).truncate());
    });
}

/// "Design" row of a board card: build time (USR_ACCESS), USERCODE, boot status.
fn design_row(ui: &mut egui::Ui, design: Option<&xilinx::DesignInfo>, visuals: &egui::Visuals) {
    let Some(d) = design else {
        ui.weak("not read");
        return;
    };
    if !d.done {
        ui.colored_label(visuals.warn_fg_color, "FPGA not configured");
        return;
    }
    let mut text = match d.timestamp() {
        Some(t) => format!("built {t}"),
        None => format!("USR_ACCESS {:08X}", d.usr_access),
    };
    if d.usercode != 0xFFFF_FFFF {
        text.push_str(&format!(" · USERCODE {:08X}", d.usercode));
    }
    let details = format!(
        "USR_ACCESS {:08X}\nUSERCODE {:08X}\nSTAT {:08X}\nBOOTSTS {:08X} ({})",
        d.usr_access,
        d.usercode,
        d.stat,
        d.bootsts,
        d.boot_status()
    );
    ui.horizontal(|ui| {
        ui.monospace(text).on_hover_text(details);
        let status = d.boot_status();
        if status != "OK" {
            ui.colored_label(visuals.warn_fg_color, format!("⚠ boot: {status}"));
        }
    });
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} kB", bytes as f64 / 1024.0)
    }
}

/// Local-time-free "age" display, e.g. "modified 5 min ago".
fn format_time(t: SystemTime) -> String {
    match SystemTime::now().duration_since(t) {
        Ok(d) if d.as_secs() < 60 => "modified just now".into(),
        Ok(d) if d.as_secs() < 3600 => format!("modified {} min ago", d.as_secs() / 60),
        Ok(d) if d.as_secs() < 86400 => format!("modified {} h ago", d.as_secs() / 3600),
        Ok(d) => format!("modified {} days ago", d.as_secs() / 86400),
        Err(_) => "modified in the future".into(),
    }
}
