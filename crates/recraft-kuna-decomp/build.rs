// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Embed the two SLEIGH spec trees (x86 and AArch64) used by the Kuna library.
//! The installed ReCraft binary does not ship a `vendor/` directory, so the
//! adapter materialises these files into a per-process temporary directory.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, out);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("spec path is below its root")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((relative, path));
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let specs = manifest.join("../../vendor/kuna/specs");
    let mut files = Vec::new();
    for processor in ["x86", "AARCH64"] {
        collect(
            &specs,
            &specs.join("Ghidra").join("Processors").join(processor),
            &mut files,
        );
    }
    println!("cargo:rerun-if-changed={}", specs.display());
    let mut generated = String::from("pub static EMBEDDED_SPECS: &[(&str, &[u8])] = &[\n");
    for (relative, path) in &files {
        // Absolute paths with forward slashes work in include_bytes! on Windows too.
        let absolute = path.to_string_lossy().replace('\\', "/");
        let relative = relative.replace('\\', "/").replace('"', "\\\"");
        let absolute = absolute.replace('"', "\\\"");
        writeln!(
            generated,
            "    (\"{relative}\", include_bytes!(\"{absolute}\")),"
        )
        .expect("write generated spec table");
        println!("cargo:rerun-if-changed={}", path.display());
    }
    generated.push_str("];\n");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("out dir"));
    std::fs::write(out_dir.join("embedded_specs.rs"), generated)
        .expect("write generated spec table");
}
