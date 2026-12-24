// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Theme tokens (ADR-016 S7, ADR-017 D2).
//!
//! One place for the shell palette; the listing keeps its IDA-ish syntax colours
//! because those are content, not chrome. The gpui component library owns the
//! widget colours — `Theme::change(ThemeMode::Dark, ..)` in `main.rs`.
//!
//! Panels call the accessor functions (`surface_0()` …) instead of constants, so a
//! theme switch takes effect on the next frame without rebuilding anything.

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeKind {
    #[default]
    Dark,
    Light,
}

impl ThemeKind {
    pub fn code_u8(self) -> u8 {
        match self {
            ThemeKind::Dark => 0,
            ThemeKind::Light => 1,
        }
    }

    pub fn from_u8(value: u8) -> Self {
        if value == 1 {
            ThemeKind::Light
        } else {
            ThemeKind::Dark
        }
    }

    pub fn other(self) -> Self {
        match self {
            ThemeKind::Dark => ThemeKind::Light,
            ThemeKind::Light => ThemeKind::Dark,
        }
    }

    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("light") {
            ThemeKind::Light
        } else {
            ThemeKind::Dark
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            ThemeKind::Dark => "dark",
            ThemeKind::Light => "light",
        }
    }
}

/// One colour scheme.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Code surfaces.
    pub surface_0: u32,
    /// Panels, menu bar, status bar.
    pub surface_1: u32,
    /// Cards, overlays, inputs.
    pub surface_2: u32,
    /// Alternating stripe in panel lists. Kept separate from `surface_1` (the
    /// window background) so a banded row never disappears into the panel edge,
    /// and from `surface_2` so the two row bands remain distinguishable.
    pub row_alt: u32,
    pub border: u32,
    pub border_strong: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    /// Row selection wash: dark tint on light, light tint on dark.
    pub selection: u32,
    /// Indent-guide hairlines in code panes: one step dimmer than the pane
    /// border so they read as background structure, not as text underlines.
    pub guide: u32,
    #[allow(dead_code)]
    pub danger: u32,
    #[allow(dead_code)]
    pub success: u32,
}

pub const DARK: Palette = Palette {
    surface_0: 0x0e1013,
    surface_1: 0x14171b,
    surface_2: 0x1a1e24,
    row_alt: 0x202a34,
    border: 0x262b33,
    border_strong: 0x333a45,
    text: 0xe4e7eb,
    muted: 0x98a2b3,
    accent: 0x40cde0,
    selection: 0x1d3a4a,
    guide: 0x232830,
    danger: 0xf87171,
    success: 0x4ade80,
};

/// IDA's classic light look: paper-white listing, grey chrome.
pub const LIGHT: Palette = Palette {
    surface_0: 0xf7f7f5,
    surface_1: 0xeceef0,
    surface_2: 0xffffff,
    row_alt: 0xdfe8ef,
    border: 0xc9ced6,
    border_strong: 0x9aa3b0,
    text: 0x1f2328,
    muted: 0x5c6672,
    accent: 0x0d7fa8,
    selection: 0xd3e9f3,
    guide: 0xe2e4e7,
    danger: 0xb42318,
    success: 0x1a7f37,
};

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn theme() -> ThemeKind {
    ThemeKind::from_u8(CURRENT.load(Ordering::Relaxed))
}

pub fn set_theme(kind: ThemeKind) {
    CURRENT.store(kind.code_u8(), Ordering::Relaxed);
}

pub fn palette() -> Palette {
    match theme() {
        ThemeKind::Dark => DARK,
        ThemeKind::Light => LIGHT,
    }
}

pub fn surface_0() -> u32 {
    palette().surface_0
}

pub fn surface_1() -> u32 {
    palette().surface_1
}

pub fn surface_2() -> u32 {
    palette().surface_2
}

pub fn border() -> u32 {
    palette().border
}

pub fn border_strong() -> u32 {
    palette().border_strong
}

pub fn text() -> u32 {
    palette().text
}

pub fn muted() -> u32 {
    palette().muted
}

pub fn accent() -> u32 {
    palette().accent
}

pub fn selection() -> u32 {
    palette().selection
}

pub fn guide() -> u32 {
    palette().guide
}

#[allow(dead_code)] // used once more panels/adoption lands
pub fn danger() -> u32 {
    palette().danger
}

#[allow(dead_code)]
pub fn success() -> u32 {
    palette().success
}

/// Colours owned by the disassembly listing (ADR-017 D2 second half).
#[derive(Clone, Copy, Debug)]
pub struct Listing {
    pub bg: u32,
    /// Odd-row band.
    pub alt: u32,
    pub cursor_bg: u32,
    pub sel_bg: u32,
    pub addr: u32,
    pub bytes: u32,
    pub mnemonic: u32,
    pub operand: u32,
    pub literal: u32,
    pub comment: u32,
    pub label: u32,
    /// Pseudo-C line-number gutter (dim, like IDA's listing gutter).
    pub line_number: u32,
    /// Numeric literals inside decompiled C.
    pub number: u32,
    /// Registers inside decompiled C.
    pub register: u32,
    /// Function, label and global names inside decompiled C.
    pub name: u32,
}

pub const LISTING_DARK: Listing = Listing {
    bg: 0x0e1013,
    alt: 0x121418,
    cursor_bg: 0x1b2b33,
    sel_bg: 0x264f78,
    addr: 0x7f7f7f,
    bytes: 0xb0b0b0,
    mnemonic: 0x569cd6,
    operand: 0xd4d4d4,
    literal: 0x6a9955,
    comment: 0x6a9955,
    label: 0xdcdcaa,
    line_number: 0x6b7482,
    number: 0xb5cea8,
    register: 0xc586c0,
    name: 0xd7d787,
};

/// IDA's classic scheme: white listing, navy mnemonics, olive labels.
pub const LISTING_LIGHT: Listing = Listing {
    bg: 0xffffff,
    alt: 0xf4f6f8,
    cursor_bg: 0xdbe7f3,
    sel_bg: 0xbcd8f5,
    addr: 0x6b7280,
    bytes: 0x4b5563,
    mnemonic: 0x0000c0,
    operand: 0x101820,
    literal: 0x0a7a0a,
    comment: 0x0a7a0a,
    label: 0x8a6d00,
    line_number: 0x707070,
    number: 0x0f6f9f,
    register: 0x7a3e9d,
    name: 0x805000,
};

pub fn listing() -> Listing {
    match theme() {
        ThemeKind::Dark => LISTING_DARK,
        ThemeKind::Light => LISTING_LIGHT,
    }
}

/// Address-space band colours (ADR-018 P1), matching the egui build's NAV_*.
pub fn nav_function() -> u32 {
    match theme() {
        ThemeKind::Dark => 0x3a5a7a,
        ThemeKind::Light => 0x8fb0cc,
    }
}

pub fn nav_instruction() -> u32 {
    match theme() {
        ThemeKind::Dark => 0x2f6a6a,
        ThemeKind::Light => 0x7fc4c4,
    }
}

pub fn nav_data() -> u32 {
    match theme() {
        ThemeKind::Dark => 0x4a6a3a,
        ThemeKind::Light => 0xa8cc92,
    }
}

pub fn nav_unexplored() -> u32 {
    match theme() {
        ThemeKind::Dark => 0x5a5a5a,
        ThemeKind::Light => 0xc4c4c4,
    }
}

pub fn nav_external() -> u32 {
    match theme() {
        ThemeKind::Dark => 0x7a3a6a,
        ThemeKind::Light => 0xc08fb4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_kinds_round_trip_and_palettes_differ() {
        assert_eq!(ThemeKind::from_code("light"), ThemeKind::Light);
        assert_eq!(ThemeKind::from_code("dark"), ThemeKind::Dark);
        assert_eq!(ThemeKind::Light.code(), "light");
        assert_ne!(DARK.surface_0, LIGHT.surface_0);
        assert_ne!(DARK.text, LIGHT.text);
        assert_ne!(DARK.guide, LIGHT.guide);
        assert_ne!(DARK.guide, DARK.border, "guides stay subtler than borders");
        assert_ne!(LIGHT.guide, LIGHT.border);
    }
}
