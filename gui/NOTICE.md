# NOTICE: kads-gui

`kads-gui` is part of the KADS workspace and is licensed GPL-2.0-or-later (see `../Cargo.toml`).

## Third-party code and assets

### Rune (MIT)

- Used as a path dependency: `rune` from the Zene Rune prototype's vendored copy,
  `side-projects/zene-rune-prototype/vendor/rune/crates/rune`, at the pinned commit
  `b53fe7236ab11225108f6aee837c2d9942f63991` (the same pin the prototype records in `app/Cargo.toml`).
- Rune's patched dependencies (`wgpu-hal`, `winit`, `parley_engine`, `accesskit_windows`) are used through
  `[patch.crates-io]` with the same vendored paths.
- Licence: MIT, Anomaly (`vendor/rune/LICENSE`, line 1 per the prototype's notes). The licence text is in that file.
- Rune's embedded Inter font is part of that dependency; see the next section.

### Inter (SIL Open Font License 1.1)

- Rune embeds Inter (Regular, Medium, SemiBold) by default (`embedded-fonts` feature). Inter is not
  copied into this directory. Its licence is SIL OFL 1.1; the copy shipped with Rune is the authoritative one.

### `src/theme.rs`: adapted from the Zene Rune prototype (GPL-2.0-or-later)

- Origin: `side-projects/zene-rune-prototype/app/src/theme.rs` in the Zene Studio program, licence GPL-2.0-or-later.
- Kept: the `rgb` sRGB-to-linear conversion, the `contrast` helper and its test.
- Replaced: the token table. The colours are the old Zene Status palette from
  `zene-queue/spec/areas/09-status-view-model.md` ("Colour constants"), not the prototype's DAW palette.
- Copyright of the original file belongs to its authors in the Zene Studio program.

### Lucide icons

- Not used by this crate. The prototype's icons (ISC, with MIT notices) are not copied here.

## Dependencies from crates.io

Listed in `Cargo.lock`. Their licences were not reviewed for this notice (unverified).
