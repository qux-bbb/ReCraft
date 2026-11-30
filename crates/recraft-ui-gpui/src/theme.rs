// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Theme tokens (ADR-016 S7).
//!
//! One place for the shell palette; the listing keeps its IDA-ish syntax colours
//! because those are content, not chrome. The gpui component library owns the
//! widget colours — `Theme::change(ThemeMode::Dark, ..)` in `main.rs`.

#![allow(dead_code)] // tokens land here first; panels adopt them as they are touched

/// Code surfaces.
pub const SURFACE_0: u32 = 0x0e1013;
/// Panels, menu bar, status bar.
pub const SURFACE_1: u32 = 0x14171b;
/// Cards, overlays, inputs.
pub const SURFACE_2: u32 = 0x1a1e24;
/// Hairline separators.
pub const BORDER: u32 = 0x262b33;
/// Focus / selection outline.
pub const BORDER_STRONG: u32 = 0x333a45;
pub const TEXT: u32 = 0xe4e7eb;
pub const MUTED: u32 = 0x98a2b3;
pub const ACCENT: u32 = 0x40cde0;
pub const DANGER: u32 = 0xf87171;
pub const SUCCESS: u32 = 0x4ade80;
