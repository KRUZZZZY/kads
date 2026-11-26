// SPDX-License-Identifier: GPL-2.0-or-later
//! KADS status palette. Adapted from the Zene Rune prototype's `app/src/theme.rs`
//! (side-projects/zene-rune-prototype, GPL-2.0-or-later): the `rgb` conversion, the `contrast`
//! helper and its test are kept; the token table is the old Zene Status palette
//! (spec/areas/09-status-view-model.md, "Colour constants"). See NOTICE.md.

use std::sync::LazyLock;

use rune::{Color, TextStyle};

use crate::data::Level;

/// sRGB `0xRRGGBB` to Rune's linear colour.
pub fn rgb(hex: u32) -> Color {
    fn dec(v: u32) -> f32 {
        let c = v as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }
    Color { r: dec((hex >> 16) & 0xff), g: dec((hex >> 8) & 0xff), b: dec(hex & 0xff), a: 1.0 }
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Window background.
    pub bg: Color,
    /// Cards and tiles (old `card`).
    pub card: Color,
    /// Bar tracks, pills when on, hovered rows (old `raised`).
    pub raised: Color,
    /// Hovered tab or control (old button hover `#22353e`).
    pub hover: Color,
    /// Hairlines and card borders.
    pub line: Color,
    pub text: Color,
    /// Secondary text and hints (old `dim`). Hints use this, not the old `faint`, which fails 4.5:1.
    pub dim: Color,
    pub ok: Color,
    /// Also the single accent: active tab, focus ring, progress.
    pub busy: Color,
    pub warn: Color,
    pub bad: Color,
    pub info: Color,
}

pub static DARK: LazyLock<Theme> = LazyLock::new(|| Theme {
    bg: rgb(0x0c151a),
    card: rgb(0x131f26),
    raised: rgb(0x1a2931),
    hover: rgb(0x22353e),
    line: rgb(0x22343d),
    text: rgb(0xe3eae8),
    dim: rgb(0x8a9aa0),
    ok: rgb(0x7fb7a6),
    busy: rgb(0xb4e05c),
    warn: rgb(0xe6b450),
    bad: rgb(0xef6b73),
    info: rgb(0x7aa7d6),
});

impl Theme {
    /// The colour for a level. `Off` is the dim text colour.
    pub fn level(&self, level: Level) -> Color {
        match level {
            Level::Ok => self.ok,
            Level::Busy => self.busy,
            Level::Warn => self.warn,
            Level::Bad => self.bad,
            Level::Info => self.info,
            Level::Off => self.dim,
        }
    }
}

/// WCAG 2.x relative-luminance contrast between two opaque colours.
#[cfg(test)]
pub fn contrast(a: Color, b: Color) -> f32 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

// Type: one face, a few sizes. Numbers use tabular figures so digits do not jitter.
pub const T_HEAD: TextStyle = TextStyle::new(26.0, 600.0);
pub const T_NUMBER: TextStyle = TextStyle::new(32.0, 600.0).features("'tnum' 1");
pub const T_NAME: TextStyle = TextStyle::new(14.0, 600.0);
pub const T_BODY: TextStyle = TextStyle::new(14.0, 400.0);
pub const T_VALUE: TextStyle = TextStyle::new(14.0, 500.0);
pub const T_SMALL: TextStyle = TextStyle::new(12.0, 400.0);
pub const T_LABEL: TextStyle = TextStyle::new(13.0, 500.0);
pub const T_SECTION: TextStyle = TextStyle::new(13.0, 600.0).tracking(0.8);
pub const T_MONO: TextStyle = TextStyle::new(13.0, 400.0).mono();
/// A headline figure inside a list row (smaller than `T_NUMBER`), tabular figures.
pub const T_FIGURE: TextStyle = TextStyle::new(22.0, 600.0).features("'tnum' 1");
/// A table value: `T_VALUE` with tabular figures so columns line up.
pub const T_STAT: TextStyle = TextStyle::new(14.0, 500.0).features("'tnum' 1");

/// Smallest pointer target, WCAG 2.2 SC 2.5.8.
pub const TARGET: f32 = 24.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_tokens_pass_contrast_on_every_surface() {
        let t = *DARK;
        for surface in [t.bg, t.card, t.raised] {
            assert!(contrast(t.text, surface) >= 4.5);
            assert!(contrast(t.dim, surface) >= 4.5);
        }
    }

    #[test]
    fn level_colours_pass_contrast_on_the_window() {
        let t = *DARK;
        for c in [t.ok, t.busy, t.warn, t.bad, t.info] {
            assert!(contrast(c, t.bg) >= 4.5);
        }
    }

    #[test]
    fn every_level_has_a_colour() {
        let t = *DARK;
        assert_eq!(t.level(Level::Ok).g, t.ok.g);
        assert_eq!(t.level(Level::Busy).g, t.busy.g);
        assert_eq!(t.level(Level::Warn).g, t.warn.g);
        assert_eq!(t.level(Level::Bad).g, t.bad.g);
        assert_eq!(t.level(Level::Info).g, t.info.g);
        assert_eq!(t.level(Level::Off).g, t.dim.g);
    }
}
