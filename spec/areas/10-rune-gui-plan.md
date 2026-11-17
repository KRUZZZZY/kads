# 10 - Rune GUI plan for the KADS status window

Status: research and plan only. Nothing was built, no cargo was run, nothing was written under the prototype.
Read on 2026-11-16. **Unverified** marks anything not checked by building or running.

Short names: `P/` = `/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/side-projects/zene-rune-prototype/`;
`R/` = `P/vendor/rune/`; `Q/` = `/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-queue/`; `S09` = `Q/spec/areas/09-status-view-model.md`.

## 0. Pin and reading

- Pin confirmed: `P/app/Cargo.toml:13` says `b53fe7236ab11225108f6aee837c2d9942f63991`; `R/.git/refs/heads/dev` and
  `R/.git/packed-refs` (`origin/dev`) hold the same hash.
- Read: prototype manifests and `app/src` (main, theme, ui, art, dock, browser; state by structure), Rune's manifests,
  API files and READMEs, notices, build logs, and the `kads-*` sources in section 6. The prototype does not use `rune-kit`
  (`P/app/Cargo.toml:15`, unused); leave it out.

## 1. Build setup to replicate

### 1.1 Dependency and patch lines

Prototype (`P/app/Cargo.toml:12-22`):

```toml
[dependencies]
rune = { path = "../vendor/rune/crates/rune" }   # pinned at b53fe72 (P/app/Cargo.toml:13)

# Rune's own patched dependencies: an app that builds Rune must repeat them (vendor/rune/Cargo.toml).
[patch.crates-io]
wgpu-hal = { path = "../vendor/rune/vendor/wgpu-hal" }
winit = { path = "../vendor/rune/vendor/winit" }
parley_engine = { path = "../vendor/rune/vendor/parley_engine" }
accesskit_windows = { path = "../vendor/rune/vendor/accesskit_windows" }
```

- Rune's own block: `R/Cargo.toml:64-81`. A dependency's `[patch]` does not reach the depending workspace
  (`R/Cargo.toml:59-63`), so the block goes in the **root** manifest of the GUI workspace.
- A git dependency (`R/README.md:49-52`) cannot carry path patches; use a path dependency to a copy at the pin (6.2).
- The `winit` and `wgpu-hal` patches are Windows/DX12 changes (`R/Cargo.toml:65-71`): inert on Linux, but must match the pin.

### 1.2 Toolchain

- `channel = "1.99.1"` with `clippy` and `rustfmt` (`P/app/rust-toolchain.toml:1-3`; Rune pins the same).
- Rune is `edition = "2024"` (`R/Cargo.toml:84`): needs a rustc with edition 2024 (1.85+, general knowledge, **unverified** here).
- The global toolchain on this box is **unverified**; the prototype used a private one (`P/env.sh:3-5`).

### 1.3 System libraries and features

- **Build (Linux)**: links `libxkbcommon` and `libwayland-client`; `-dev` packages needed (`R/crates/rune/README.md`,
  section "Linux", lines 2425-2446).
- **Run**: windowed runs need `libxkbcommon-x11`; GPU runs need a Vulkan driver (same section). The prototype ran on an
  RTX 5070 Ti via Vulkan on KDE Wayland (`P/README.md:110-112`). GL or software fallback: **unverified**.
- **Fonts**: Inter is embedded (`R/crates/rune/Cargo.toml:9-12`); fontconfig opens at run time (`:111`), no headers needed.
- **Default features** (`R/crates/rune/Cargo.toml:8`): `accessibility`, `dbus`, `svg`, `embedded-fonts`, `ogg-audio`,
  `metal-backend` (Apple only). Build with defaults first; trim later, measured.

### 1.4 Profiles and build cost

- Profiles count only at the workspace root; copy the prototype's `[profile.dev]` (`P/app/Cargo.toml:24-29`). Its
  line-tables reason is `R/Cargo.toml:87-88`. Prototype numbers: `app/target/` about **5.2 GB** for three profiles
  (`P/README.md:41`); `--profile perf` from scratch **1 min 15 s** at `-j10` (`P/README.md:42`). KADS GUI build time
  **unverified**; use `-j2` (`Q/.cargo/config.toml:2`) and check free disk first.

## 2. Program skeleton (window, event loop, refresh, draw)

### 2.1 The prototype's entry points (quoted)

`P/app/src/main.rs:127-136`: the window, the event loop and the hooks.

```rust
fn main() {
    rune::run(AppSpec::<App> {
        min_size: Some((1100.0, 640.0)),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        scenes: SCENES,
        ..AppSpec::new("Zene Studio (Rune prototype, simulated playback)", (1366.0, 768.0), init, ui::view)
    });
}
```

Periodic refresh, `P/app/src/main.rs:55-77` (abridged). `poll` runs each frame, returns whether visible state changed,
and schedules timers:

```rust
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    s.engine.advance(now, &s.project);
    let playing = s.playing();
    let mut changed = playing != s.was_playing;
    s.was_playing = playing;
    s.sync_live();
    if playing { tx.wake_after(Duration::from_millis(8)); }   // real condition also covers meters (main.rs:71)
    if changed { tx.instant(); }
    changed
}
```

Other hooks: `setup(s, waker: Waker)` (`P/app/src/main.rs:49-51`, `art.rs:29-30`); `on_key(...) -> bool` (`main.rs:80-86`);
`fn view(s: &S, cx: &mut Cx<S>) -> El` (`P/app/src/ui.rs:102`).

### 2.2 KADS shape (design, **not compiled**)

- `setup` starts a worker that owns the SQLite handle and calls the `Waker` per snapshot; `poll` drains the channel and
  returns `true` only on new data; `on_key`: `r` refreshes, `1`-`6` pick a tab (`Key::Text(String)`, `R/crates/rune/src/edit/keys.rs:29-31`).
- Window 1180 x 820, minimum 880 x 560 (`S09` line 142). `poll` runs at frame start (`R/crates/rune/src/tooling.rs:33-35`);
  whether it runs while idle is **unverified**. If not, add `tx.wake_after(Duration::from_secs(1))` (`el/tx.rs:337`).

## 3. Widgets and primitives (exact calls)

| Need | Call (file:line) | Prototype use |
|---|---|---|
| Text | `text(s).font(TextStyle).color(c)` (`R/crates/rune/src/el.rs:90`); `label()` helper | `P/app/src/ui.rs:48-50` |
| Text style | `TextStyle::new(size, weight)`, `.tracking`, `.features`, `.mono()` (`R/crates/rune/src/tok.rs:92,108,114,99`) | `P/app/src/theme.rs:124-131` |
| Box, row, column | `el()`, `row()`, `col()` (`R/crates/rune/src/el.rs:270,275,281`); `.gap .padding .grow .min_h .w_full .center` | `P/app/src/ui.rs:117-118` |
| Rectangle | `el().size(w,h).radius(r).fill(c).border(1.0,c)`; `.w(f)` (`R/crates/rune/src/el/layout.rs:8,30`) | `P/app/src/dock.rs:54-58` |
| Coloured bar (quota) | track `el().size(w,8).radius(4).fill(raised)`, child fill `el().w(w*pct/100).h(8).fill(level)`, min 8 px when pct > 0 (`S09` 186-188). Animated: `.live_rect(&Live<[f32;4]>)` (`R/crates/rune/src/el.rs:365`) | `P/app/src/timeline.rs:103-105` |
| Custom drawing | `canvas(shape).size(w,h)`; `Shape::new().stroke(pts,w,c)`, `.line(a,b,w,cap,c)` (`R/crates/rune/src/el.rs:326`; `shape.rs:57,62,89`) | `P/app/src/browser.rs:180` |
| Scroll list | `col().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false })` (`R/crates/rune/src/el/scroll.rs:16,249`); `tx.scroll_into_view(key)` | `P/app/src/browser.rs:92`; `main.rs:111` |
| Tab bar | `row().key(k).role("tab").checked(on).focusable(true).cursor(Cursor::Pointer)`; active: `border_sides([0,0,2,0], accent)` | `P/app/src/dock.rs:19-27,35-39` |
| Button | `row().center().h(TARGET+2).px(8).radius(5).fill(control).hover(c).role("button").focusable(true)` | `P/app/src/ui.rs:52-55` |
| Press | `.on_press(\|s: &mut App\| ..)` (`R/crates/rune/src/el/handlers.rs:6`); `on_press_tx` for focus | `P/app/src/ui.rs:35-41` |
| Card | `col().radius(20).fill(panel).border(1.0,line).padding(18.0).gap(12.0)`; title per `S09` 190-192 | `P/app/src/ui.rs:74-76` |
| Keyboard | `AppSpec.on_key` (`R/crates/rune/src/tooling.rs:39`); `KeyEvent { key, mods }` (`R/crates/rune/src/edit/keys.rs:10-15,116`) | `P/app/src/main.rs:80-125`; `P/app/src/command.rs:222-224` |
| Focus ring, theme | `cx.focus_ring(2.0,1.0,c)` (`R/crates/rune/src/runtime/cx.rs:171`); `cx.system_dark()` (`:131`) | `P/app/src/ui.rs:19,104` |
| Timer, redraw | `tx.wake_after(Duration)` (`R/crates/rune/src/el/tx.rs:337`); `tx.wake_at(due)` (`:356`); `tx.instant()` (`:639`) | `P/app/src/main.rs:72,75` |
| Headless test | `Runtime::new(state, view, (w,h), Env { system_dark, scale })` (`R/crates/rune/src/runtime.rs:843`) | `R/examples/hello/src/main.rs:34-57`; `P/app/src/tests.rs:21-22` |

Layout caveat (`R/crates/rune/README.md`, about lines 22-30): a `grow()` child of an auto-height column collapses to 0 pt,
and each scroll list needs a bounded ancestor and `min_h(0.0)` on every column between it and the viewport.

## 4. theme.rs: palette, fonts, mapping

### 4.1 What the prototype's theme.rs gives

- `rgb(hex) -> Color` converts sRGB to Rune's linear colour (`P/app/src/theme.rs:8-15`); always go through it.
  `struct Theme` (`:17-50`), `DARK`/`LIGHT` (`:54-100`), `theme(dark)` (`:102-104`), `contrast(a,b)` (`:116-121`; the
  header says a test covers the tokens, `:1-2`), `on_accent_for(bg)` (`:138-141`). Copy the test with the table.

### 4.2 Old palette onto a KADS `Theme`

Old colours: `S09` 208-231. The prototype `Theme` has no status colours, so add a `levels` sub-struct.

| Old | Hex | KADS token | Use |
|---|---|---|---|
| bg | `#0c151a` | `bg` | window |
| card | `#131f26` | `panel` | cards, tiles |
| raised | `#1a2931` | `control` | bar track, pills on, buttons |
| button hover / pill hover | `#22353e` / `#16242b` | `control_hover` / `hover_soft` (new) | hover |
| line | `#22343d` | `line` | borders, dividers |
| text / dim / faint | `#e3eae8` / `#8a9aa0` / `#5d6e75` | `text` / `text_dim` / `text_faint` | text tiers |
| ok / busy / warn / bad / info | `#7fb7a6` / `#b4e05c` / `#e6b450` / `#ef6b73` / `#7aa7d6` | `levels.*` | level colours |
| busy | `#b4e05c` | **proposed** `accent` | focus ring, active tab, progress |

- Accent is a **proposal**. The old window had no accent; the prototype's rule is one. Using `busy` keeps the old look.
- Drop the DAW tokens `select`, `mute`, `solo`, `meter`, `meter_hot`, `tracks`, `TRACK_COLOR_NAMES`, `scrim`
  (`P/app/src/theme.rs:43-52`). Keep `on_accent_for`: dark text on `#b4e05c` is 12.09:1 (computed here).
- The old app is dark only; skip the light table (`P/app/src/theme.rs:78-100`).

### 4.3 Fonts and sizes

Inter is the default family (`R/crates/rune/src/tooling.rs:54`). Old sizes (`S09` 233-255): headline 26/600;
number tile 32/600; plan multiple 18/600; lane name 14/600; body 14/400; health value 14/500; hint and notes 12/400;
dim 13/400 (`T_BODY`); card title 13/600 uppercase, `.tracking(0.8)`; event time 13 `.mono()` (fontconfig resolves it
on Linux, `R/crates/rune/README.md` about line 1185; an installed mono face is **unverified**).

### 4.4 Contrast (computed here from the hex values, not from a repo test)

- `text` 15.12 on bg, 13.74 on card; `dim` 6.34 / 5.76; `ok`, `busy`, `warn`, `bad`, `info` all pass 4.5:1.
- **`faint` `#5d6e75`: 3.47 on bg, 3.16 on card, 2.81 on raised. Fails 4.5:1.** The old hints use it. Raise
  `text_faint`, or limit it to decoration. Put to the owner.

## 5. Licence and NOTICE

- **Rune**: MIT, Anomaly (`R/LICENSE` line 1; `R/Cargo.toml:85`). Inter is SIL OFL 1.1 (`P/NOTICE.md:3-5`). Ship both notices.
- **Prototype app code** and **KADS workspace** are GPL-2.0-or-later (`P/app/Cargo.toml:5`, `P/NOTICE.md:16`, `Q/Cargo.toml:8`):
  copying `theme.rs` and its test into `Q/gui/` is same-licence. Add a source-and-date header; list it in `gui/NOTICE.md`.
- **Lucide icons**, if used (`P/tools/gen_icons.py`): ISC with MIT notices; ship `P/assets/lucide/LICENSE` (`P/NOTICE.md:6-9`).
  Other dependencies' licences: **unverified**. Engineering note, not legal advice.

## 6. Plan: `Q/gui/`, crate `kads-gui`

### 6.1 Own workspace root

`Q/Cargo.toml:1-3` (`members = ["crates/*"]`) does not list `gui/`, so `gui/Cargo.toml` needs its own `[workspace]`
(without it cargo should refuse; **unverified**). Alternative: `exclude = ["gui"]` in `Q/Cargo.toml`, not done here.

### 6.2 Rune path (two options)

- **A (now)**: `../../zene-studio-program/side-projects/zene-rune-prototype/vendor/rune/...` for rune and the four patches; no copy,
  but the build depends on the prototype directory.
- **B (later)**: copy `R/` to `Q/vendor/rune/` at the pin, with `.git` (about 267 MB; mostly `.git`, `demo/`, `research/`).

### 6.3 `gui/Cargo.toml` (Option B paths)

```toml
[workspace]
resolver = "2"

[package]
name = "kads-gui"
version = "0.1.0"
edition = "2024"                 # Rune is edition 2024 (R/Cargo.toml:84)
license = "GPL-2.0-or-later"     # as Q/Cargo.toml:8
[dependencies]
rune = { path = "../vendor/rune/crates/rune" }
kads-core = { path = "../crates/kads-core" }
kads-store = { path = "../crates/kads-store" }
kads-dispatch = { path = "../crates/kads-dispatch" }
kads-quota = { path = "../crates/kads-quota" }
kads-ui = { path = "../crates/kads-ui" }
anyhow = "1"
serde_json = "1"
chrono = { version = "0.4", default-features = false, features = ["clock", "std"] }
rusqlite = { version = "0.32", features = ["bundled"] }   # as Q/Cargo.toml:16, for the read-only probe
[patch.crates-io]
wgpu-hal = { path = "../vendor/rune/vendor/wgpu-hal" }
winit = { path = "../vendor/rune/vendor/winit" }
parley_engine = { path = "../vendor/rune/vendor/parley_engine" }
accesskit_windows = { path = "../vendor/rune/vendor/accesskit_windows" }
[profile.dev]
debug = "line-tables-only"
[profile.dev.package."*"]
debug = false
opt-level = 1
```

### 6.4 `gui/.cargo/config.toml` and toolchain

```toml
[build]
jobs = 2
target-dir = "../target/gui"
```

A relative `target-dir` resolves against the parent of `.cargo/` (cargo rule, **unverified** on this cargo): `Q/target/gui`,
apart from `Q/target` (`Q/.cargo/config.toml:2-3`). Add `gui/rust-toolchain.toml` with channel 1.99.1.

### 6.5 Module layout

```
gui/src/
  main.rs        AppSpec, setup, poll, on_key, view (2.1-2.2)
  theme.rs       copy of P/app/src/theme.rs + header; KADS tokens (4.2)
  state.rs       tab, Option<Snapshot>, receiver, theme, selected unit, log filter
  data.rs        worker thread: config, store, probes, build; Snapshot { vm, read_at, error }
  widgets.rs     card, section title, bar(pct, level), kv_row, chip, pill, button, tab_bar
  views/mod.rs   Tab enum (old four from S09 146-152, plus Why and Log); header, tab_bar, body
  views/overview.rs    needs attention, number tiles, working now, first milestone, progress (S09 153-161)
  views/work.rs        lane cards (dot, name, state, model+effort, account), merge train, ladder (S09 162-170)
  views/resources.rs   plan quotas (amber 75, red 90), this machine, build KVs, plan value (S09 171-177)
  views/activity.rs    open buttons, recent events, pipeline notes (S09 178-185)
  views/why.rs         dispatch explanations from vm["kads"] (viewmodel.rs:121)
  views/log.rs         audit log over events with a filter (new)
```

### 6.6 Data path (worker thread)

1. **Home**: `--home`, else `$KADS_HOME`, else `~/.config/kads/<instance>` (`Q/crates/kads-cli/src/ctx.rs:17-30`; `Ctx` is private, copy it).
2. **Config and store path**: `ConfigSet::load(&home)` (`Q/crates/kads-core/src/config/mod.rs:114`); store at `home.join(state_dir).join("kads.db")` (`ctx.rs:48-51`).
3. **Store**: `Store::open(&path)` (`Q/crates/kads-store/src/lib.rs:62-76`). **Not read-only**: creates the directory, sets WAL, runs
   migrations; the CLI does the same (`ctx.rs:54-57`). Open once and keep it on the worker; the connection is private (`lib.rs:55-57`).
4. **Resources**: `kads_dispatch::Resources` from `kads_quota::resources::available_ram_gb()` (`Q/crates/kads-quota/src/resources.rs:16`),
   `free_disk_gb(root)` (`:24`), `gaming_active(&res.gaming_command)` (`:97`); replicates the private `live_resources`
   (`Q/crates/kads-cli/src/dispatch_cmds.rs:44-52`). `gaming_active` may block 5 s (`resources.rs:101`): worker only.
5. **World, plan, view model**: `World::load(&store, now, resources)` (`Q/crates/kads-dispatch/src/world.rs:36`); `evaluate(&set, &w)`
   (`engine.rs:165`), the body of `tick` (`dispatch_cmds.rs:61-65`, `pub(crate)`); `kads_ui::build(&set, &store, &w, &plan, now)`
   (`Q/crates/kads-ui/src/viewmodel.rs:56`). Store read failures become `attention` items (`viewmodel.rs:1-35`).
6. **Hand over**: send the `Snapshot` on the channel, then call the `Waker`.

**Change detection**: a second, read-only rusqlite connection (`SQLITE_OPEN_READ_ONLY`) runs `SELECT max(id) FROM events`
(table at `Q/crates/kads-store/src/migrations.rs:20`; column `id` **unverified**). Probe every **1 s** (proposal; cheap).
Rebuild when the max changes or 15 s have passed. The 15 s is the old refresh (`S09` 257-266); the 60 s stale threshold is
`S09` 197-206. A 15 s-only probe would notice changes late, hence 1 s.

Log view: `Store::events(&EventFilter)` (`lib.rs:129`; fields `lib.rs:46-53`; meanings **unverified**).

### 6.7 Risks

1. **Store is not read-only** (step 3). One long-lived connection; plan a read-only open in `kads-store`.
2. **Duplicated CLI logic**: `Ctx`, `live_resources`, `tick` are private to `kads-cli` and will drift. Proposal: a shared library.
3. **Heavy pull**: `kads-ui` brings ratatui, crossterm, chrono, serde_json (`Q/crates/kads-ui/Cargo.toml:8-17`). Splitting the view
   model out avoids the terminal stack. Effect **unverified**.
4. **Blocking subprocess**: `gaming_active` (`resources.rs:97-105`) stays off the UI thread.
5. **Linux packages and display**: build needs `libxkbcommon-dev`, `libwayland-dev`; run needs `libxkbcommon-x11` and Vulkan
   (`R/crates/rune/README.md` 2425-2446). Without a display `rune::run` panics (`R/crates/rune/README.md` ~614). Keep
   `kads status` and `kads tui` as the fallback.
6. **Layout pitfalls** (section 3 caveat). Test every tab at 880 x 560.
7. **Pre-release framework** (`R/README.md`, "Add it"): expect churn; update the pin deliberately, re-copying the four patch sources.
8. **Heavy defaults** (`dbus`, `accessibility`, `svg`): trim only after a measured build. No KADS GUI measurement exists.
9. **Faint text fails contrast** (4.4). **Toolchain and disk**: use the 1.99.1 pin, `-j2`, check free disk (`rm` only trashes).

## 7. Open questions for the owner

1. Accent: `busy` (`#b4e05c`) as the single accent, or a separate KADS accent?
2. Faint text: raise above 4.5:1, or decoration only?
3. Rune path: Option A now, or copy to `Q/vendor/rune` (Option B)?
4. Refresh: 15 s rebuild with a 1 s change probe, or another cadence?
5. Move `Ctx`, `live_resources`, `tick` into a shared crate now, or after the first window works?
6. Six tabs at 1180 px, or four with Why and Log under Activity?
