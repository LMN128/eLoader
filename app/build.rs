// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
// Exposes the content of the repository VERSION file as ELOADER_VERSION and, for
// Windows targets, embeds the application icon and version information into the exe.

fn main() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../VERSION");
    println!("cargo:rerun-if-changed={}", path.display());
    let version = std::fs::read_to_string(&path)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    println!("cargo:rustc-env=ELOADER_VERSION={version}");

    println!("cargo:rerun-if-changed=assets/icon/eloader.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon/eloader.ico")
            .set("ProductName", "eLeMeNt Loader")
            .set("FileDescription", "eLeMeNt Loader")
            .set("LegalCopyright", "Jan Kucera / LMN128, GPL-3.0")
            .set("ProductVersion", &version)
            .set("FileVersion", &version);
        res.compile().expect("cannot embed the Windows icon");
    }
}
