// Local ReCraft vendoring change: upstream fingerprints the whole Kuna workspace
// (including the CLI and test harness) into build-stamp environment variables. The
// vendored subset has no harness/CLI and shares decode crates with vendor/kuna, so
// emit inert fingerprints; ReCraft pins the upstream commit in vendor/README.md.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=KUNA_ENGINE_SOURCE_FINGERPRINT=0000000000000000");
    println!("cargo:rustc-env=KUNA_HARNESS_SOURCE_FINGERPRINT=0000000000000000");
}
