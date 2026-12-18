// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
// Embeds every bridge bitstream found in bridge/bin (<variant>.bin) into the binary.
// A board variant whose bitstream has not been built yet falls back at run time
// (see `Board::bridge_fallback`).

use std::fmt::Write;
use std::path::Path;

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bridge/bin");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("bridge/bin not found")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".bin").map(str::to_string)
        })
        .collect();
    names.sort();
    let mut out = String::from("&[\n");
    for name in &names {
        let path = dir.join(format!("{name}.bin"));
        println!("cargo:rerun-if-changed={}", path.display());
        let path = path.display().to_string().replace('\\', "/");
        writeln!(out, "    ({name:?}, include_bytes!({path:?})),").unwrap();
    }
    out.push(']');
    let target = Path::new(&std::env::var("OUT_DIR").unwrap()).join("bridges.rs");
    std::fs::write(target, out).unwrap();
}
