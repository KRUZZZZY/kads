# 09 - Status view model and window layout (Zene Status)

Scope: the view model that `status/ui/zene_status_app.py --json` emits, the QML that renders it (`status/ui/Main.qml`),
and where each field's data comes from in `status/zene_status.py`. Read 2026-11-16 from the zene-bunny-fix runtime.
Source paths are under `/home/kruzzzzy/.local/share/zene-bunny-fix/status/`; cites are `app:N` for
`ui/zene_status_app.py`, `qml:N` for `ui/Main.qml`, and `zs:N` for `zene_status.py`.

**Verification status.** The app and collector were not executed (packet rule). The JSON shape below is derived by reading
`build()` (app:41-230) and the `zs:` helpers it calls. Anything that needs a live run is marked unverified.

---

## (a) The `--json` view model

`main()` prints `json.dumps(build(z.collect()), default=str, ensure_ascii=False)` (app:233-234, 256-258). There is no
`error` key and no try/except around it. If `collect()` raises, `--json` fails with a traceback (window mode catches it,
app:308-310). `default=str` turns any non-JSON value into a string.

Annotated skeleton (29 top-level keys, in emitted order):

```
{
  "at": "HH:MM:SS",          // local time of this read                            app:44
  "day": "Mon 16 Nov",       // date label; QML does not bind it                   app:44
  "epoch": 1763300000.0,     // unix seconds of this read; drives the "x s ago"    app:44
  "lanes": [...],            // one per configured loop lane (enabled or not)      app:53-61
  "sessions": [...],         // running agent processes                            app:63-64
  "accounts": [...],         // one per Claude account: status text, lane names    app:65-66
  "train": {...},            // merge-train state, hosted CI, fix base             app:68-85
  "health": [5 chips],       // header chips: fix loop, QA loop, train, CI, prep   app:87-97
  "quotas": [...],           // plan-quota bars                                    app:105
  "machine": [...],          // host bars: CPU, GPU, RAM, /tmp, disk               app:106-107
  "builds": [...],           // running cmake/ctest trees                          app:108-109
  "top": "name n.n, ...",    // busiest other programs (cores)                     app:110
  "plan_value": [...],       // what each plan's allowance is worth                app:117-126
  "progress": {bugs,features} | null,   // completion tracker                    app:129-136
  "v24": [5 kv],             // verdicts in the last 24 h                          app:138-142
  "delivered": [kv],         // workflow "delivered" counts, labels from keys      app:143-144
  "totals": {...},           // all-time counts                                    app:145
  "numbers": [4 tiles],      // QA pending, reworks, features ready, accepted 24 h app:149-156
  "queue_line": "str",       // one-line queue summary                             app:157
  "ladder": [kv],            // feature-ladder counts, sorted by value desc        app:158-159
  "tiers": "str",            // "Feature tiers: ..." note or ""                    app:160
  "milestones": [...],       // checklists with live item state                    app:163-167
  "events": [...],           // newest first, at most 14                           app:169-171
  "notes": [str],            // hand-written ORCH-STATUS notes                     app:172
  "pipeline_notes": [str],   // derived notes (ladder, task prep, ranking, CI)     app:173
  "background": [3 kv],      // Clef re-triage, scoping, Luna slots                app:174-176
  "schedule": [...],         // model pause state, plus OpenCode Go hold           app:177-180
  "attention": [...],        // rule-derived "needs you" items                     app:182-208
  "headline": {text,level,sub}          // header line and its colour level      app:210-229
}
```

Level vocabulary used everywhere: `ok`, `busy`, `warn`, `bad`, `info`, `off`. Unknown levels render as `faint` (qml:36-38).

### (a1) Top-level keys

| key | type | meaning | built at | QML binding (qml:) |
|---|---|---|---|---|
| `at` | str | local `HH:MM:SS` of this read | app:44 | 175 (header "Updated") |
| `day` | str | `%a %d %b` | app:44 | not bound |
| `epoch` | float | unix seconds of this read | app:44 | 18 (age) |
| `lanes` | list | loop lanes with live state | app:53-61 | 277, 279, 291, 369-371 |
| `sessions` | list | running agent sessions | app:63-64 | 292-305 |
| `accounts` | list | Claude accounts: status, assigned lanes | app:65-66 | 409-415 |
| `train` | obj | merge train state, lines, hosted CI | app:84-85 | 388-405 |
| `health` | list[5] | header chips | app:89-97 | 204-213 |
| `quotas` | list | plan-quota bars | app:105 | 462 |
| `machine` | list | host bars | app:107 | 467 |
| `builds` | list | running build/test trees | app:108-109 | 470-472 |
| `top` | str | busiest other programs | app:110 | 468 |
| `plan_value` | list | per-plan value rows | app:126 | 478-489 |
| `progress` | obj or null | bugs and features trackers | app:136 | 349-359 |
| `v24` | list[5] | verdict counts, 24 h | app:138-142 | 444 |
| `delivered` | list | delivered counts on current train | app:144 | 449 |
| `totals` | obj | all-time counts | app:145 | 345 |
| `numbers` | list[4] | headline tiles | app:149-156 | 256-265 |
| `queue_line` | str | queue summary line | app:157 | 425 |
| `ladder` | list | feature-ladder counts | app:158-159 | 429-434 |
| `tiers` | str | tier note (card hint) | app:160 | 424 |
| `milestones` | list | checklists | app:163-167 | 309 (first only), 321-338 |
| `events` | list | recent log lines | app:170-171 | 520-529 |
| `notes` | list[str] | hand-written notes | app:172 | 534 |
| `pipeline_notes` | list[str] | derived notes | app:173 | 534 |
| `background` | list[3] | background job values | app:174-176 | 419 |
| `schedule` | list | model schedule and holds | app:177-180 | 418 |
| `attention` | list | "needs you" items | app:183-208 | 236-250 |
| `headline` | obj | header text, colour, sub-line | app:229 | 163, 168-169 |

Keys the app computes but does **not** emit: `duet` (`duet_status`, zs:825-878), `bench` (zs:380-395), `usage`, `codex`,
`clef` and `scope` raw strings (these reach the view only as `background` and `quotas`). `vm.day`, `train.fix_base`,
`train.ci_train`, `milestones[].goal` and `lanes[].tiers` are emitted but never shown by the QML.

### (a2) Nested shapes

| path | type | meaning | built at |
|---|---|---|---|
| `lanes[].name` | str | lane name from `LANES.json` | app:58; zs:329 |
| `lanes[].model` | str | configured model, or the model of the record it holds | app:58; zs:328-343 |
| `lanes[].effort` | str | reasoning effort (same source as model) | app:58 |
| `lanes[].account` | str | account in use; `"X (next: Y)"` when it differs from config | app:59; zs:741-744 |
| `lanes[].tiers` | str | tiers joined with `, ` (unused by QML) | app:59 |
| `lanes[].state` | str | `disabled` / `holds <cluster> (<outcome>, round N)` / `waits until the personal account reaches its usage limit` / `free / building` | app:56; zs:880-894 |
| `lanes[].level` | `busy`/`off`/`ok` | busy if state starts with `holds`; off if disabled | app:57 |
| `sessions[].who` | str | Claude, Luna, Sol, OpenCode, DeepSeek or MiniMax | app:63; zs:91-157 |
| `sessions[].role` | str | fix, review, feature, bug hunt, integration, train repair, etc. | zs:91-157 |
| `sessions[].item` | str | unit or work-item name | zs:80-89 |
| `sessions[].detail` | str | effort or model string | zs:91-157 |
| `sessions[].min` | int | minutes since start (rounded) | app:64 |
| `accounts[].name` | str | account key (`personal`, `work`, ...) | app:65; zs:692 |
| `accounts[].status` | str | `five-hour cap N%; ...; usage updated HH:MM` | zs:692-739 |
| `accounts[].lanes` | str | assigned enabled lanes, or `no enabled lanes` | zs:692-739 |
| `train.state` | str | `Idle` / `Building` / `Train agent working` / `Stuck` / `Unknown` | app:69; zs:267-302 |
| `train.level` | `ok`/`busy`/`warn`/`bad` | from state (unknown maps to `warn`) | app:70 |
| `train.lines` | list[str] | release line, GitHub backup, fix base, last merge-train line | zs:967-990 |
| `train.fix_base` | str | fix base commit (unused by QML) | app:84; zs:357 |
| `train.ci` | str | hosted-CI note, or `""` | app:81 |
| `train.ci_level` | `bad`/`busy`/`ok`/`off` | from runs, then text | app:82-83 |
| `train.ci_train` | str | train name for CI (unused by QML) | app:85 |
| `train.runs[]` | `{name,status,level}` | latest commit's CI jobs | app:72-80 |
| `health[].label` | str | Fix loop, QA loop, Merge train, Hosted CI, Task prep | app:90-96 |
| `health[].value` | str | up / draining / down; train state; CI text; prep text | app:90-96 |
| `health[].level` | str | ok / warn / bad / off | app:91-96 |
| `quotas[]`, `machine[]` | `{name,pct,note,level}` | pct rounded to 1 dp; level from `pct_level` | app:100-104 |
| `builds[]` | `{kind,where,target,by,cores,min}` | kind `tests` or `build`; by = merge train / port job / fix loop / Claude / manual | app:108-109; zs:574-659 |
| `plan_value[]` | `{plan,per_pct,week,multiple}` | multiple is `xN.N`; OpenDesign line has an estimate tail | app:117-125 |
| `progress.bugs` / `.features` | `{done,left,pct,rate,eta,done_word,extra}` | pct 1 dp; eta is a text string | app:129-135 |
| `v24[]`, `numbers[]`, `ladder[]`, `delivered[]`, `background[]` | `{label,value}` (numbers adds `sub`) | labels from code; `delivered` labels have `_` replaced | app:138-159, 174-176 |
| `totals` | `{fix_verdicts,features}` | all-time line counts | app:145 |
| `milestones[]` | `{name,goal,ready,done,total,items[]}` | ready = all items done | app:163-167 |
| `milestones[].items[]` | `{label,done,sub}` | sub = unit + status text | app:165-166 |
| `events[]` | `{t,msg,noise}` | t `HH:MM`; msg cut to 220 chars; noise = starts with `autoscale:` | app:170 |
| `schedule[]` | `{model,text,level}` | text `paused: <reason> (<why>)` or `allowed now`; hold adds an OpenCode Go row | app:177-180 |
| `attention[]` | `{level,text}` | levels bad / warn / info | app:183-208 |
| `headline` | `{text,level,sub}` | level ok / busy / bad | app:211-229 |

---

## (b) QML layout (`ui/Main.qml`)

**Window.** 1180 x 820, minimum 880 x 560, title "Zene Status", background `pal.bg` (qml:8-11). `vm` is set from the
`updated` signal (qml:46-50). The stack shows the tab from `backend.startTab`, which is the `--tab N` argument (qml:15;
app:259-260, 283-284).

**Header** (qml:154-224), top to bottom:
1. Headline row: status dot 16 px (qml:161-165) · headline 26 px DemiBold (168) · sub-line 13 px dim (169) · right column
   "Updated HH:MM:SS" (173-177) and age text (178-182): `reading...` while busy, `stale · N min ago` when stale, `last read failed`
   on error · Dev mode pill (184-191) · refresh button, the ↻ glyph (192-197).
2. Health chips (200-216): one per `health[]`; dot, label (13 px dim), value (14 px Medium).
3. Tab pills (217-223): labels from qml:220, in order **Overview, Work, Resources, Activity**.

**Overview** (qml:233-363):
1. Card "Needs attention" (234-251). Hint = item count. Rows from `attention`. Empty state "Nothing needs you right now."
2. Row of four number tiles (253-269) from `numbers`: value 32 px DemiBold, label Medium, sub 12 px.
3. Row (271-341): card "Working now" (274-306). Hint = count of off lanes. Non-off lanes, then a rule, then `sessions`.
   Beside it, the first milestone only (308-340): hint `done of total`; one bar segment per item; open items with an
   amber ring; "Done: ..." line.
4. Card "Progress" (343-362). Hint = all-time verdicts and features. Two bars, Bugs and Features (349-359). Bar level is
   fixed `busy` (354), so the progress bars never change colour. Note line: `last 24 h: N fixed · extra · at this rate: eta`.

**Work** (qml:366-452):
1. Card "Lanes" (367-382). Hint = configured count. Sorted with off lanes last at opacity 0.55 (371, 374). Columns: dot,
   name (150 px, DemiBold), state (min 220 px), model + effort (200 px dim), account (150 px dim).
2. Row (383-421): "Merge train" (385-404): KV State with level, Fix base / Last line lines, Hosted CI KV, CI job chips
   (28 px high, radius 14). Beside it "Claude accounts" (405-420): account name, status, `lanes:`; then `schedule` KVs and
   `background` KVs.
3. Card "Feature inventory" (422-438). Hint = `tiers`. Then `queue_line`, then ladder tiles (height 54, min width 120).
4. Row (439-451): "Last 24 hours" (`v24` KVs) and "On the current train" (`delivered` KVs).

**Resources** (qml:455-493):
1. Row (456-474): "Plan quotas" (458-463), hint literal `amber from 75 %, red from 90 %` (461), bars from `quotas`.
   "This machine" (464-473): bars from `machine`, then "Busiest other programs (cores): <top>" (468), then build KVs
   (470-472, level `busy`).
2. Card "Plan value" (475-492). Hidden when empty (478). Rows: plan name (200 px, DemiBold), week and per-% text, and the
   multiple in 18 px busy-green.

**Activity** (qml:497-536):
1. Card "Open" (498-517): eight action buttons calling `backend.open(what)` with keys from app:241-252 (classic, control,
   ao, fixlog, trainlog, digest, logs, pipeline). Then the "Rune prototype · Claude Fable 5.2 · medium" button (514),
   which is Zene-specific.
2. Card "Recent events" (518-531). Hint = autoscale count and shown/hidden. Time column in monospace 13 px. Autoscale rows
   are dim. Toggle pill "Show/Hide autoscale lines" (530).
3. Card "Pipeline notes" (532-535): `pipeline_notes` followed by `notes`, all dim.

**Bars and KV rows** (components, qml:87-109 and 129-137). A bar is a name, a value label `N %` (`valueText`, qml:92), an
8 px track (`pal.raised`, radius 4) and a fill in the level colour. The fill is at least 8 px when pct > 0. The KV row is a
150 px dim key, a 9 px dot when a level is given, and value text.

**Cards** (qml:63-86). Radius 20, fill `pal.card`, 1 px `pal.line` border, 18 px padding, 12 px spacing. Title 13 px
DemiBold uppercase, letter spacing 0.8, dim. Hint 12 px faint, right-aligned.

**Page gutter.** Each page's column is at x 24 and width minus 48 (qml:138-146), with 14 px spacing. Header margin 24 (qml:156).

---

## Colour thresholds

Thresholds are set in Python, not QML:
- `pct_level(p, warn=75, bad=90)` returns `bad` if `p >= 90`, `warn` if `p >= 75`, else `ok` (app:37-38). Used by `quotas`
  and `machine` rows (app:103).
- QML only maps level to colour (qml:36-38). The hint at qml:461 is a literal string that repeats 75 and 90.
- Attention rules hard-code 90, not the constant: quota at `>= 90` (app:195), disk/RAM/tmp at `>= 90` (app:201). So an
  amber quota (75-89 %) never produces an attention item.
- Stale: `age > refreshSeconds * 4` (qml:19), i.e. more than 60 s at a 15 s refresh. The header dot then turns faint
  (qml:163) and the age text turns amber (qml:176, 180).

## Colour constants (hex)

Source: `pal` object, qml:22-35.

| name | hex | used for |
|---|---|---|
| bg | `#0c151a` | window background (qml:11); text on the "Dev mode ON" pill (189) |
| card | `#131f26` | cards and number tiles (71, 260), health chips (206) |
| raised | `#1a2931` | pills when on (115), button fill (124, 194), bar track (102), ladder/CI chips (396, 431), unfinished milestone squares (318) |
| line | `#22343d` | 1 px borders (72, 116, 125, 188, 206) and dividers (225, 417, 511) |
| text | `#e3eae8` | primary text (27) |
| dim | `#8a9aa0` | secondary text, `Dim`, KV keys (28, 58) |
| faint | `#5d6e75` | hints, stale age text, unknown level (29; 37) |
| ok | `#7fb7a6` | level ok (30) |
| busy | `#b4e05c` | level busy; progress bars; Dev mode ON fill; plan multiple; done milestone squares (31, 318) |
| warn | `#e6b450` | level warn; stale or error text (32, 176, 180); open milestone rings (326) |
| bad | `#ef6b73` | level bad (33) |
| info | `#7aa7d6` | level info, attention (34) |

Literal colours outside `pal`: pill hover `#16242b` (115); button hover `#22353e` (124, 188, 194).

Icon `ui/zene-status.svg` (64x64 viewBox; used only as the window icon, app:346-348, not drawn by the QML):
tile `#12222a` (line 2), rim `#2a4450` (line 3), pulse `#b4e05c` (line 4), dot `#7fb7a6` (line 5). The tile colour is
close to `card` (`#131f26`) but not the same value.

## Fonts and sizes

No font family is set; Qt's default sans is used. The only explicit family is `monospace` on event times (qml:525).

| element | size | weight | qml |
|---|---|---|---|
| headline | 26 | DemiBold | 168 |
| number tile value | 32 | DemiBold | 263 |
| body text (`T`) | 14 | normal | 55 |
| dim text (`Dim`) | 13 | normal | 58 |
| card title | 13 | DemiBold, uppercase, tracking 0.8 | 80 |
| card hint, bar note, CI job status, ladder label | 12 | normal | 82, 108, 400, 434 |
| health chip value | 14 | Medium | 212 |
| tab pill | 14 | Normal, DemiBold when on | 117 |
| action button | 13 | normal | 126 |
| lane name | 14 | DemiBold | 376 |
| plan multiple | 18 | DemiBold | 489 |
| ladder tile value | 18 | DemiBold | 433 |
| event time | 13 | monospace | 525 |
| refresh glyph | 18 | normal | 195 |

Radii: card 20; number tile 20; pill 17; action 18; health chip 17; ladder tile 16; CI chip 14; bar track 4 (8 px high);
dot 4.5 (9 px); header dot 8 (16 px); round buttons 18 (36 px).

## Refresh

- Python: `REFRESH_S = 15` (app:27). A `QTimer` calls `backend.refresh` every 15 s (app:367-370). `refresh` skips if a
  read is already running (app:318-319).
- QML clock: a 1000 ms timer updates `now` (qml:51) so the age text ticks.
- Cached inside the collector: `progress()` 120 s (zs:189); `history_index()` 5 s (zs:1341); `machine()` takes a
  0.5 s sample on first look (zs:579).
- Single instance: local socket `zene-status-app` (app:337-344). Not needed by KADS.

---

## (c) Data sources, and what KADS can supply

Classes: **K** = KADS SQLite store (units, jobs/runs, reviews, verdicts, events, quota_samples, account_blocks, gate_results,
lanes from `lanes.toml`, trains) per DESIGN §5 and D-03. **A** = needs a KADS adapter or probe (process scan, systemd,
host metrics, provider files). **Z** = Zene-specific: needs a pluggable "extra panel" source.

| view field(s) | Python source (zs: unless stated) | class |
|---|---|---|
| `at`, `day`, `epoch` | clock, zs:310 | K |
| `health` Fix loop / QA loop | pid files and `/proc` cmdline, zs:48-55, 311-312; `STOP-FIX`, zs:313 | A (dispatcher status from `control`, D-12; no separate fix or QA loops, D-08) |
| `health` Merge train, `train.state` | systemd `show` on two units, `SOL-QUEUE.jsonl`, zs:267-302 | K trains and train_members; A for systemd |
| `train.lines` | `TRAIN-VERSIONS.json`, `TRAIN-BACKUP-STATUS.json`, `FIX-BASE`, `logs/merge-train.log`, zs:967-990 | K for the train; Z for the file formats |
| `train.ci*`, `health` Hosted CI, `runs[]` | `TRAIN-CI-STATUS.json`, zs:352 | A (kads-train CI) with Z naming |
| `health` Task prep, `pipeline_notes` | `TASK-PREPARATION-STATUS.json` zs:353; `TASK-RANKING-STATUS.json`; `FEATURE-LADDER-STATUS.json`; zs:796-812 | Z |
| `lanes[]` config (name, model, effort, account, tiers, enabled) | `LANES.json`, zs:329-343 | K (`lanes.toml`) |
| `lanes[].state`, `holds`, `level` | lane records in `state/*.json` matched by lane name, zs:328-343; `lane_state`, zs:880-894 | K (lanes_runtime, jobs, gate_results) |
| `lanes[].state` "waits until personal limit" | `LANES.json work_after_personal_limit` and `CLAUDE-LIMIT-UNTIL`, zs:885-890 | K (account_blocks, policy) |
| `sessions[]` | `ps -eo pid,ppid,etimes,args` and process ancestry, zs:91-157 | K for runs (jobs table); A for the process scan and who/role labels |
| `accounts[]` status and lanes | `USAGE.json` claude_accounts, `CLAUDE-USAGE.<name>.json`, `CLAUDE-ACCOUNT-LIMITS.json`, `CLAUDE-<kind>-UNTIL[.acct]` flags, zs:692-739 | K (account_blocks, accounts.toml, quota_samples) |
| `quotas` Claude 5 h / week | `usage_rows` / `claude_account_rows`, zs:747-756 | K (quota_samples, D-04 `command`/`file` probes) |
| `quotas` OpenCode Go windows | `USAGE.json` opencode_go, zs:757-758 | A (probe) |
| `quotas` OpenDesign 5 h / week | `DSH-USAGE.jsonl` and `dsh/home/provider-limits.json`, zs:430-462 | A (probe or own step ledger); estimate, unverified |
| `quotas` Luna (Codex) week | `codex-banked-reset/state.json`, zs:355, 760-764 | A (probe) |
| `machine` CPU, RAM, /tmp, swap, disk | `/proc/stat`, `/proc/meminfo`, statvfs, zs:487-511, 574-659 | A generic host metrics (not in store) |
| `machine` GPU, GPU memory | `nvidia-smi`, zs:543-563 | Z |
| `builds[]`, `top`, `by` (merge train / port job / fix loop) | cmake/ctest process trees, zs:574-659 | Z |
| `plan_value[]` | `PLANS.json` (read by the app at app:117), and `opendesign_value`, zs:464-485 | Z (K if plan prices go in quotas.toml) |
| `progress.bugs` | accepted verdicts in `state/*.json`, `qwenfix.load_queue()`, `TRIAGED-PASSES`, zs:181-253 | K for done/left/rate/eta (units, verdicts); Z for `found` and `ports` |
| `progress.features` | `plans/queue-050.jsonl`, git log on fix base, `SPLIT-UNITS.json`, `DONATION-GOALS.md`, zs:181-253 | Z (units inventory) |
| `v24` | verdicts in `logs/qa.log`, last 24 h, zs:159-176 | K (verdicts, events) |
| `delivered` | `WORKFLOW-STATUS.json`, zs:365 | Z |
| `totals` | line counts of `ACCEPTED.tsv`, `FEATURES-ACCEPTED.tsv`, zs:362-363 | K (verdict counts) |
| `numbers` QA pending, reworks | `qa/pending/*.json`, `rework/*.json`, zs:358-359 | K (reviews, rework state) |
| `numbers` features ready | `FEATURE-LADDER-STATUS.json` ready and inventory, zs:351 | K if tiers in config; Z for category rules |
| `queue_line` | `cq`, `fq`, `qa_pending`, `rework`, zs:815-822 | A (formatting over K counts) |
| `ladder`, `tiers` | `FEATURE-LADDER-STATUS.json` counts and tiers, zs:796-812 | K (tiers.toml, unit counts by state) |
| `milestones[]` | `MILESTONES.json` plus unit status from `history_index()`, zs:772-794, 1338 | Z (extra panel) |
| `events[]` | tail of `logs/fix.log` and `logs/qa.log`, zs:56-70, 379 | K (events table; `autoscale:` is a Zene log prefix, KADS needs an event kind) |
| `notes` | `ORCH-STATUS.json` notes, zs:320 | Z (hand-written) |
| `background` | `clef-retriage.log`, `feature-scope.log` last lines, feature-briefs count, `LUNA-CAP`, zs:314, 375-377 | Z |
| `schedule[]`, `hold` | `MODEL-SCHEDULE.json`, `OPENCODE-FREE.json`, `opencode_free.off_schedule` (external import, not read), `OPENCODE-GO-HOLD`, zs:356, 367-374 | K (schedules D-05, holds); the import is unverified |
| `attention`, `headline` | rules over the fields above, app:183-229 | K (generic, belongs in the view-model builder) |

**Summary.** Rows marked purely K are the lane config, lane runtime, accounts and quotas, verdicts, queue counts, tiers,
schedules and the events log; KADS's store can back them once the tables exist. Rows that are purely Z have no KADS
equivalent and need the pluggable "extra panels" source: milestones, GPU, build trees and launcher labels, `plan_value`,
`delivered`, `background`, `notes`, the feature-category text, and the Task-prep, ranking and CI file formats. Mixed rows
(for example `progress`, `sessions`, `train`) split between the two. The class assignments are a reading of the source,
not checked against the KADS schema, which is still being written.

Outside this view model: the classic window's duet panel (zs:825-878), benchmark tables (zs:380-395, 1195) and the unit
history browser (zs:1338-1660) are not in `--json`. Treat them as separate work if KADS needs them.

## Port notes (observations from reading the source)

1. Amber quota bars never raise an attention item, because attention checks `>= 90` (app:195). A KADS port should decide
   whether that is intended.
2. `progress` can be `null` (app:136 via `safe`). The QML handles it (qml:349), so KADS should allow null too.
3. `--json` has no error envelope. A collector exception is a traceback (app:234). KADS should emit an error object instead.
4. `accounts[]` drops the usage numbers. They reach the view only through `quotas[]` (app:65-66 vs 747-756).
5. Event text is cut to 220 characters (app:170). The noise filter depends on the `autoscale:` text prefix.
6. The `progress` bars are always busy-coloured (qml:354), so they never show amber or red.
