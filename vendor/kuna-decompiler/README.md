# Vendored Kuna decompiler subset

Source: [Noelo-Lab/kuna](https://github.com/Noelo-Lab/kuna) tag `v1.1025`, commit
`5e8f99d69ea16ba9064c5769cb9459dafd8e8de0` (Apache-2.0; see `LICENSE` and `NOTICE`).

ReCraft keeps this **decompiler-only** subset separate from `vendor/kuna` (the SLEIGH decode
runtime it already used). The vendored crates are `kuna-decomp`, `kuna-analysis` and
`kuna-console`; `kuna-base`, `kuna-num` and `kuna-sleigh` are shared with `vendor/kuna` so the
same package names do not collide in ReCraft's lockfile.

Local changes vs. upstream:

- dropped the `managed/` workspace members (`kuna-jvm` / `kuna-managed` / `kuna-dex`), the CLI,
  the SLEIGH compiler, verifier crates and the test harness that ReCraft does not call;
- stripped `[[test]]`, `[[bin]]`, `[[bench]]`, `[[example]]` and `[dev-dependencies]` entries
  from the copied manifests, and omitted `tests/` trees;
- `crates/kuna-console/build.rs` now emits inert source-fingerprint values instead of hashing the
  upstream workspace (which is not present here);
- the workspace manifest points the three decode crates at `../kuna/crates/*`.

No Rust source under `crates/*/src` was modified. ReCraft's root `Cargo.lock` governs the actual
dependency versions.
