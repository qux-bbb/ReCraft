# Vendored Kuna SLEIGH runtime

This directory contains the SLEIGH decode runtime that ReCraft uses for AArch64
instruction decoding, vendored from [Noelo-Lab/kuna](https://github.com/Noelo-Lab/kuna)
at commit `5e8f99d69ea16ba9064c5769cb9459dafd8e8de0` (2026-12-25, release v1.1025).

- `crates/kuna-base`, `crates/kuna-num`, `crates/kuna-sleigh`: `src/` only. These are
  Apache-2.0 code (`LICENSE`, `NOTICE`); the original per-file content is unmodified.
- `specs/Ghidra/Processors/AARCH64`: the AArch64 SLEIGH specifications vendored by Kuna
  from Ghidra 12.1.2, plus a compiled `data/languages/AARCH64.sla` generated with Kuna
  v1.1025's Rust `slacomp` (`kuna specs`).

Local changes are limited to packaging: the three crates live in this standalone
workspace, their manifests point at it instead of the Kuna workspace, and the upstream
test targets are omitted. Two warnings in `kuna-sleigh` are silenced by deleting an
unused import and by reading a dead assignment. The SLEIGH compiler and the rest of
Kuna are not included.

ReCraft consumes these crates through path dependencies in `recraft-decode`. Alongside
the rest of ReCraft they are distributed under AGPL-3.0-only; the vendored files remain
Apache-2.0 and retain their upstream notices. See the repository `NOTICE.md` as well.
