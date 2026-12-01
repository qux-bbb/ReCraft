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
    pub border: u32,
    pub border_strong: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    #[allow(dead_code)]
    pub danger: u32,
    #[allow(dead_code)]
    pub success: u32,
}

pub const DARK: Palette = Palette {
    surface_0: 0x0e1013,
    surface_1: 0x14171b,
    surface_2: 0x1a1e24,
    border: 0x262b33,
    border_strong: 0x333a45,
    text: 0xe4e7eb,
    muted: 0x98a2b3,
    accent: 0x40cde0,
    danger: 0xf87171,
    success: 0x4ade80,
};

/// IDA's classic light look: paper-white listing, grey chrome.
pub const LIGHT: Palette = Palette {
    surface_0: 0xf7f7f5,
    surface_1: 0xeceef0,
    surface_2: 0xffffff,
    border: 0xc9ced6,
    border_strong: 0x9aa3b0,
    text: 0x1f2328,
    muted: 0x5c6672,
    accent: 0x0d7fa8,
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

#[allow(dead_code)] // used once more panels/adoption lands
pub fn danger() -> u32 {
    palette().danger
}

#[allow(dead_code)]
pub fn success() -> u32 {
    palette().success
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
    }
}
