// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Embeds `assets/recraft.ico` as the executable's icon, matching the egui build
//! (`crates/recraft-ui` sets the same file as the window icon). Explorer, the taskbar
//! and alt-tab fall back to this resource when the window itself sets no icon, which is
//! the case for gpui: `WindowOptions` has no icon field.
//!
//! gpui's window has no icon hook either, so the resource is the whole story on Windows.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/recraft.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // rc.exe resolves relative paths against its own working directory, so the .rc is
    // generated in OUT_DIR with an absolute path to the shared icon.
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/recraft.ico");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let rc = out_dir.join("recraft-icon.rc");
    std::fs::write(
        &rc,
        format!(
            "1 ICON DISCARDABLE \"{}\"\n",
            icon.display().to_string().replace('\\', "\\\\")
        ),
    )
    .expect("write the generated .rc");

    if embed_resource::compile(&rc, embed_resource::NONE) != embed_resource::CompilationResult::Ok {
        eprintln!("warning: failed to embed the icon resource");
    }
}
