# KADS configuration reference

Every key the `kads` queue reads from its configuration directory: type, default, meaning, the
validation rules that apply, and an example. The types and defaults come from the serde
attributes in `crates/kads-core/src/config/*.rs`; the cross-file rules come from
`crates/kads-core/src/config/validate.rs`. The commented example instance is
`examples/zene/*.toml`, which `kads init` writes. Design decisions are cited as `D-xx`
(`spec/DECISIONS.md`).

Keys with no runtime reader are marked **parsed only**. They are read, validated and kept, but no
code outside `kads-core/src/config` uses them (checked by search on 2026-11-16). The list is at the
end of this file.

---

## Where the configuration lives

- **Directory.** `~/.config/kads/<instance>`. `<instance>` defaults to `zene` and is set with
  `--instance NAME`. Override the whole directory with `--home DIR`, or with the `KADS_HOME`
  environment variable (`crates/kads-cli/src/cli.rs:14-18`).
- **Files.** Ten TOML files, loaded in this order:
  `repo.toml`, `lanes.toml`, `providers.toml`, `accounts.toml`, `quotas.toml`, `pairings.toml`,
  `tiers.toml`, `policy.toml`, `stages.toml`, `schedule.toml`.
  `repo.toml` is required. The other nine default to empty when absent (`config/mod.rs`, `FILES`).
- **Unknown keys are errors.** Every struct uses `deny_unknown_fields`. A misspelt key fails the
  load with its file, line and column.
- **`kads init [--force]`** writes the example config into the directory, then validates it. It
  never deletes. `--force` overwrites files that already exist (`cli.rs:29-33`).

## Validation

- Every problem in every file is collected in one pass, not just the first. Each error prints as
  `file:line:col: message`, for example `lanes.toml:12:1: lane 'f-duet': pairing 'x' is not defined
  in pairings.toml`. Positions come from the TOML parser or from a search for the offending key.
- Warnings never fail a load. They are: a tier that no enabled lane uses; an enabled lane that
  lists tiers while no `[[tier]]` is defined; a `[[policy]]` whose `expires` date has passed; a
  `[[job]]` with `task = "ci"` while `[ci].enabled` is false.
- `kads config check` loads and validates every file and prints the result.
- **Version gate (D-117).** Any file may start (before its first `[table]`) with
  `kads_min_version = "X.Y.Z"`. A binary older than that refuses the file with one line,
  `<file>:<line>:1: this file needs kads X.Y.Z or newer (kads_min_version); this binary is A.B.C`, instead
  of a list of unknown-field errors. Set it whenever a file uses a key only a newer binary knows (the
  binary's version is the workspace version; it is bumped with such keys). Binaries before 0.2.0 do not
  know the key itself and refuse it as an unknown field, which is the same outcome.
- **Strict and lenient readers (D-117).** The supervisor, `kads config check` and every command that
  writes refuse unknown keys. The read-only views (`kads status`, `why`, `slots`, `rank`, `agents`,
  `health`, `tui`, the status line, the GUI) drop a key they do not know and print
  `kads: warning: <file>:<line>: unknown field `x` ignored ...` on stderr, so a config written for a
  newer binary never blinds them. A version gate still refuses in both modes.
- **Rejected for long (D-117).** While the files on disk are rejected the supervisor runs on its last good
  copy; after 10 minutes of that it sends one pipeline notice ("config on disk rejected for N min ...",
  data `check = "config_rejected"`), once per rejection spell (kv `config.rejected.since`,
  `config.rejected.noticed`; cleared when the files load).

## Hot reload and control

- `kads run` (the supervisor) polls the directory every 2 seconds for changes (D-10). A valid set
  replaces the live configuration.
- An invalid edit is rejected. Its errors are reported with file and line, and the previous
  configuration stays live. The same rejected content is reported once, not on every poll
  (`config/watch.rs`).
- `kads reload` asks the running supervisor to reload at its next cycle. `kads stop` asks it to stop
  and start nothing new. Both are rows in the store's `control` table, not files (D-12).

## Editing from the command line

- `kads lane list | show | enable | disable | set | add | remove | clone` edits `lanes.toml`.
- `kads policy list | enable | disable | explain` edits `policy.toml`.
- Both use `toml_edit`, so comments survive (D-11). There is no runtime override layer. The file is
  the truth.
- `kads lane set <name> key=value ...` takes TOML literals. Anything that is not a TOML literal is
  stored as a string.
- Other keys are edited by hand. The next poll picks the change up.

## Conventions used below

- **Durations** are a number and a unit: `s`, `m`, `h`, `d` or `w` (long forms such as `min` or
  `hours` also parse). Examples: `15s`, `10m`, `3h`, `1d`. (`timeutil.rs:6-19`, D-05)
- **Clock times** are `HH:MM`, 24-hour.
- **Days** are `Mon-Fri`, `Sat,Sun`, `Mon-Wed,Fri`, or `daily`. `*`, the empty string and `daily`
  all mean every day (`timeutil.rs:63`).
- **Time zones** are `UTC` (the default), `local`, or a fixed offset `+HH:MM` / `-HH:MM`. `Europe/London`
  is the one named zone: its UK summer-time rule (EU rule since 1996, hard-coded, not read from a tz
  database) is in `kads-core/src/timeutil.rs`. Other named zones are not supported (D-07, D-66).
- **Timestamps** are RFC 3339 with an offset. **Dates** are `YYYY-MM-DD`.
- **Enumerations** are exact lowercase strings unless shown otherwise.
- **Table notation.** `[name]` is a table. `[[name]]` is an array of tables, and its keys are written
  `[[name]].key`. `[profile.<name>]` is a map keyed by the name in the header.
- **Required** keys are marked **required** in the Default column. Every other key has the default
  shown.

---

## Session accounts (D-56)

A session runs under one account, and quota admission, the pace gate and the Start record all
judge that account. It is resolved the same way for every session of a lane:

1. the lane's own `account` (lanes.toml), if set;
2. else the `account` of the agent the lane's role picks for the unit (agents.toml). A lane's
   own runner counts as the implicit agent `lane:<name>`. For a pairing agent, the lead's model;
3. else the `default_account` of the provider that serves that agent's model (providers.toml). For
   a pairing, the lead's model.

The lane's own account always wins. A lane with no account of its own is judged on the account of
the unit it would start, so the agent is chosen first (the same rule the job uses at launch). When no
unit is picked, every account the lane's agents may run under is judged. `kads doctor` reports
rule `lane-account` (info) for each enabled lane whose sessions resolve to no account at all. A
refusal on a lane without an account of its own names where the account came from, for example
`(account codex from agent sol-train)`.

## repo.toml

The repository the queue works on: branch naming, the commands that build and test it, the gates a
train must pass, the train's bar and settings, resource floors, and where reports go.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[repo].name` | string | **required** | Short name for logs, digests and report titles. Must not be empty. |
| `[repo].path` | string | **required** | Absolute path of the git checkout the queue reads and merges into. Must not be empty. |
| `[repo].base_branch` | string | `"main"` | Branch that trains merge back into. |
| `[repo].fix_base` | string | `""` | Line that bug and feature fixes branch from. Read by the job runner (`kads-job/src/run.rs`). |
| `[repo].worktree_root` | string | `""` | Directory where per-lane git worktrees are created, as `kads-<unit>` under it. Empty means the parent of `repo.path`. A relative path is taken from the instance directory (`kads-job/src/run.rs:724`). |
| `[repo].upstream_base` | string | unset | Upstream branch to rebase onto. **parsed only.** |
| `[branches].bug` | string | `"bugs/kads-{id}"` | Branch template for bug units. `{id}` is the unit id. |
| `[branches].feature` | string | `"feat/{id}"` | Branch template for feature units. |
| `[branches].port` | string | `"port/{id}"` | Branch template for port units. |
| `[branches].integration` | string | `"integration/{id}-{target}"` | Branch template for integration branches. `{id}` and `{target}`. |
| `[branches].train` | string | `"train-{n}"` | Name of a merge train's branch. `{n}` is the train number (`kads-train/src/train.rs` `next_number`). It also marks the train's own branches (with `-attempt-<n>` renames) whose dirty worktree a train saves and cleans by itself (D-168, `is_train_head`). |
| `[commands].prepare` | string | `""` | Run in a unit's worktree before each fix session, after the fix base is merged in (D-74). `{worktree}`, `{base}`, `{instance}`, `{run_dir}` and `{unit}` are filled in (shell-quoted). Output goes to `<run_dir>/prepare.log`. A non-zero exit holds the unit as `blocked-build`; no session starts. A failure whose log names a machine cause (disk full, quota, read-only file system, no memory, a git ref or lock; D-162) instead puts the unit back in the queue and sets the infra hold (gate `infra_hold`). Empty: no prepare step. |
| `[session_env]` | table of strings | empty | Environment variables every lane-run session and the prepare command get (D-75). A leading `~/` (also after each `:`) is the home directory; `${NAME}` is the value KADS inherited, so `PATH = "~/shims:${PATH}"` prepends. A provider's own `env` wins. The keys pass a provider sandbox's env allowlist. |
| `[commands].prepare_timeout_s` | integer | `0` | Seconds before the prepare command is killed. `0` means 7200. |
| `[commands].configure` | string | `""` | Configure step. **parsed only.** |
| `[commands].build` | string | `""` | Build used by the train before it runs the bar. Empty skips the build step (`train.rs:316`). |
| `[commands].test` | string | `""` | Full test run. **parsed only.** |
| `[commands].test_focused` | string | `""` | Focused test run. `{tests}` is replaced by a test name (`train.rs:645`). Empty means a reversal check cannot confirm a branch (`train.rs:654`). |
| `[commands].lint` | string | `""` | Lint step. **parsed only.** |
| `[commands].submit_check` | string | `""` | Command run by the submit check of a fix (`kads-job/src/run.rs:492`). |
| `[[gate]]`.name | string | **required** | Name shown in the gate table. Train gates run in file order before a train promotes. |
| `[[gate]]`.command | string | **required** | Command run for the gate. |
| `[[gate]]`.row_regex | string (regex) | `^\s*(\S+)\s+\S+\s+(PASS\|FAIL\|SKIP)\s*$` | Matches one result row per output line. Group 1 is the gate row id, group 2 the verdict. Must compile. |
| `[[gate]]`.ok_exit | [i32] | `[0]` | Exit codes that count as a pass for the whole command. |
| `[[gate]]`.timeout_s | u64 | `3600` | Seconds before the command is killed and counted as failed. |
| `[[gate]]`.retry | u32 | `0` | Re-runs after a failure. |
| `[[gate]]`.exclude | [string] | `[]` | Row ids that do not count. |
| `[rules].files` | [string] | `[]` | Repository files every lane is asked to read before it starts. |
| `[rules].checklist_section` | string | `""` | Heading in the first rules file that holds the review checklist. **parsed only.** |
| `[product].description` | string | `""` | One line given to every prompt so agents know what they are changing (`kads-job/src/brief.rs`). |
| `[product].language` | string | `""` | Language and toolchain shown to agents. **parsed only.** |
| `[product].realtime_rule` | string | `""` | Rule for audio or other realtime paths, as the example describes it. **parsed only.** |
| `[negctl].product_globs` | [string] | `["**/*"]` | Changed files that count as product code. A negative control must touch these (`kads-job/src/checks.rs:251`). |
| `[negctl].not_product_globs` | [string] | `["tests/**", "docs/**"]` | Changed files that do not count as product code. |
| `[negctl].test_globs` | [string] | `["tests/**"]` | Files that count as tests. A test-only change cannot prove a product fix (`kads-job/src/review_job.rs:682`). |
| `[negctl].build_command` | string | `""` | Build for the negative control. `{targets}` is replaced with an empty string (`checks.rs:207`). Empty skips the build. |
| `[negctl].test_command` | string | `""` | Test for the negative control. `{regex}` selects the tests and `{junit}` is the report file (`checks.rs:210-212`). Empty means the check is not judged. |
| `[negctl].timeout_s` | u64 | `3600` | Seconds allowed for the whole negative-control run. |
| `[[negctl.submit_rules]]` | [table] | `[]` | Submit-check pattern rules over the added lines of a unit's diff (`checks.rs`, `rule_hits`, `rule_items`). Each rule: `name`; `label` (row label, default `name`); `kinds` (unit kinds, empty = all); `files` (globs of the files it reads, empty = all); `line` (Rust regex on each added line, required); `context` (regex on the hunk's function context, empty = any); `mode`: `forbid` (any hit is a WARN) or `require` (applies when a changed file matches `files`; passes with one matching line); `include_comments` (default false: lines starting `//`, `*` or `/*` are skipped); `hint` (appended to the detail when the rule does not pass); `fail` (FAIL instead of WARN). A rule with no `line` or a bad pattern is a FAIL row. The Zene instance carries the three PY rules (realtime-audio-path, posix-absolute-path, gui-drive) in `instances/zene/repo.toml`. None configured: no rows are added. |
| `[scope_guard].enabled` | bool | `false` | Scope guard (D-68, PY `scope_guard.py`): adds one pre-submit row, "patch stays inside the finding's scope", to a bug unit's submit check when the patch changes product files outside the finding's neighbourhood or is large. Product files are the `[negctl]` product globs; feature units are not checked (`kads-job/src/scope_guard.rs`). Off: no row. |
| `[scope_guard].fail` | bool | `false` | `false`: the row is WARN and does not block the submit. `true`: FAIL, which sends the work back once with the other failed checks. |
| `[scope_guard].max_product_lines` | u64 | `200` | Changed product lines (added plus deleted) before the row notes a large patch. The zene instance keeps it equal to `[prompt_vars].scope_max_product_lines`. |
| `[train].min_candidates` | u32 | `25` | Accepted candidates needed before a train is cut (`train.rs:178`). |
| `[train].max_wait_h` | f64 | `24.0` | Hours a train waits for candidates before it goes anyway (`train.rs:179`). |
| `[train].max_merges` | u32 | `40` | Most branches merged in one train (`train.rs:200`). |
| `[train].cohort_max_wait_h` | f64 | `24.0` | Hours a cohort waits before it is cut. **parsed only.** |
| `[train].max_reverts` | u32 | `6` | Reverts allowed in one train before it stops (`train.rs:326`). |
| `[train].bisect_per_run` | u32 | `2` | Bisections per train attempt (stream/train). A broken build, or a new bar failure no file name pins, is bisected over the merge states (the fix base first; with verified repairs, the last merge state too) to the merge that introduces it; that merge is taken off and the train rebuilt without it. A base that already fails, the repairs on top, or a step that cannot be judged (infrastructure) blames no merge. With the budget spent, the train fails without blaming anyone. |
| `[train].max_bar_runs` | u32 | `3` | Full bar runs per train attempt: the first, and one more after each set of culprits is taken off. A train never promotes on a bar that did not run on its final tree (stream/train). |
| `[train].max_port_attempts` | u32 | `3` | Train conflicts allowed per issue (kv `train.conflicts.<issue>`). Each train that finds the issue's branch conflicting sends it back for a rebase (its port unit; a port unit is reworked); past this count the unit is held with the files as the reason (stream/train). |
| `[train].union_files` | [string] | `[]` | gitattributes patterns the train merges with git's `union` driver (both sides' added lines kept), for append-only registries. Passed to git as `-c core.attributesFile=<temp file>` on the train's `merge-tree` and `merge` only; the repository's attributes are untouched (stream/train). |
| `[train].scan_factor` | u32 | `3` | Candidates the train's dry run looks at, as a multiple of `max_merges`, so a train fills its slots with branches that merge cleanly. The rest wait for a later train (stream/train). |
| `[train].bar_command` | string | `""` | Full bar run. `{jobs}` is replaced by `bar_jobs` (`train.rs:369`). Empty skips the bar. |
| `[train].full_build_command` | string | `""` | Whole-tree build the train's build step runs in place of `[commands].build` (D-103). `{jobs}` is replaced by the bar's job count (`bar_jobs`, or the lower value the autopilot set after an out-of-memory train). Use it when `[commands].build` makes only part of the tree and the bar compiles the rest: a compile break in a test target is then caught before the bar and handled like any build break. A build failure is first pinned by reversal: the merges (newest first, at most 3) that changed a file a GCC/Clang `path:line[:col]: error:` line names are reverted one at a time and the build rerun; the first whose reversal builds is taken off with "build broke after merge (pinned by reversal: <file>)". Paths in the log are made relative to the worktree; build-directory paths (`build*/`, `cmake-build*/`, `CMakeFiles`, `*_autogen`) are ignored. Otherwise the merges are bisected with this command (`bisect_per_run`, `max_reverts`, infrastructure faults blame nobody). Empty: the build step runs `[commands].build` as before (`kads-train/src/train.rs` `train_build_command`, `try_pin_build`). Without it, a bar whose own build breaks fails naming the first compile error: "bar build failed: <file>:<line>: <message>; set [train] full_build_command so the train can blame the merge". |
| `[train].alone_command` | string | `""` | The rerun of one new bar failure alone, before the train blames a merge (D-114). `{test}` is the test name, `{test_re}` the anchored, escaped regex `^name$`, so `ctest -R '{test_re}' -j1` runs exactly that test. A pass alone records the test in the train's `flaky` list with a note "passed alone (<log>): flaky, not a failure", and the train goes on; a failure alone is noted "failed alone too (<log>)" and is pinned, bisected or blamed as before. The pin's reversal check uses it too. Empty: the rerun is `[commands].test_focused` with `{tests}` (unanchored), as before. zene: `. scripts/train-env.sh && cd build/tests && ctest -R '{test_re}' -j1 --no-tests=error --timeout 600 --output-on-failure`. |
| `[train].bar_jobs` | u32 | `8` | Parallel jobs for the bar. Lowered toward `bar_jobs_floor` after an out-of-memory train (`kads-train/src/autopilot.rs:186`). |
| `[train].bar_jobs_floor` | u32 | `2` | Lowest value the bar job count may fall to (`autopilot.rs:186`). |
| `[train].baseline_file` | string | `""` | File of test names that already fail on the base line. These are known failures, not regressions (`train.rs` `bar_phase`). Resolution (all three list files, D-99): empty means no list; an absolute path is used as is; a relative path is joined onto `[repo] path` (the product checkout, not the config directory). A set path whose file does not exist is an error for `kads config check`, and the train refuses to start (verdict `aborted`, "train list file missing: ..."); it is never read as an empty list (`TrainCfg::list_files`). |
| `[train].exclude_file` | string | `""` | File of lane names held out of the next train, one per line (`train.rs` `select`). Resolved as `baseline_file`. |
| `[train].first_file` | string | `""` | File of lane names merged first, in file order (`train.rs` `select`). Resolved as `baseline_file`. |
| `[train].generated_files` | [string] | `[]` | Generated files a train does not hand-merge (`train.rs:209`). |
| `[train].worktree` | string | `""` | Checkout the train merges into (`train.rs` `worktree`); empty is the repository itself. Found dirty on a train branch or a detached head, it is saved to `<runs_dir>/train/dirty-<stamp>/` and cleaned (`reset --hard`, `clean -fd`, never `-x`) before the train runs; on any other branch the train postpones and `kads health` check `train_worktree` goes red from the second postponement (D-168). |
| `[train].doctor_streak` | u32 | `2` | Consecutive identical failures before the train doctor runs (`kads-train/src/doctor.rs:89`). |
| `[train].doctor_max_exclusions` | u32 | `3` | Most branches the train doctor may name in one diagnosis (`doctor.rs:99`). |
| `[train].process_rss_mb` | u64 | `0` | Resident-memory budget per process of a train command (bar, build, focused test, gate), in MiB. A process over it is killed and the train fails with `RESOURCE FAILURE`. `0` is no budget. `ZENE_TRAIN_PROCESS_RSS_MB` overrides it (`kads-train/src/train.rs`, `rss_limit_mb`). |
| `[train.versions].milestone` | [u32; 2] | (none) | Milestone `[major, minor]` of the display versions, for example `[0, 4]` for 0.4.x (`kads-train/src/versions.rs`). Present enables the version ledger. The instance seeds it with `kads import-legacy` (TRAIN-VERSIONS.json), so it needs no `seed` (D-64). |
| `[train.versions].stage` | string | (none) | Pre-release word of the display versions, for example `"alpha"`. Legacy rows carry their own words; `import-legacy` checks each row's words against its numbers. |
| `[train.versions].feature_cluster_prefixes` | [string] | `[]` | Cluster-id prefixes that make a promoted train a feature delivery, for example `"Q050-"`. A feature train advances the feature number and resets the revision. |
| `[train.versions].feature_branch_prefixes` | [string] | `[]` | Branch prefixes that make a merged lane a feature delivery, for example `"feat/050-"`. |
| `[train.versions.seed].train` | string | (none) | Already promoted train the ledger starts from, used only while the ledger is empty. Without a seed the first promotion is refused. |
| `[train.versions.seed].sha` | string | (none) | Promoted commit of the seed train. |
| `[train.versions.seed].feature_train` | u32 | (none) | Feature number of the seed version. |
| `[train.versions.seed].revision` | u32 | (none) | Revision of the seed version. |
| `[train.handoff].enabled` | bool | `false` | A failed or aborted train (and a postponement past `[train.watch].postponed_alert_h`) is handed once to the supervise step as a `train-watch` unit with `data.job` `failure` or `postponed`, and the doctor ladder does not run while it is on (the Python SOL-QUEUE). Dedupe: one hand-off per train failure (its `trains` row) and per postponed next train (`kads-train/src/handoff.rs`). The answer to a failure hand-off is relayed as one pipeline notice (train, reason, Sol's summary, any repair queued), and a postponed answer's `owner_decision` as one "Needs you" notice (`kads-job/src/agent_run/supervise.rs`). |
| `[train.handoff]` one unit per train | (behaviour) | | D-156. While a train's hand-off unit is open (at the step, pending, waiting or running), every later hand-off of the same train (a failure, a culprit, a CI failure, a rejected repair, a postponement) is added to it as one more case (kv `supervise.case.<unit>.<NNN>`) instead of a new unit. The session's prompt has every case so far; cases that arrive while it runs go to a follow-up session after its answer (not a restart). After the step closes, a late case goes to a new unit. A test-pinned culprit handed off this way gets no port job (D-159). |
| `[train.handoff].culprits` | bool | `false` | D-140. With `enabled` also true: a branch the train took off because a test was pinned on it (`pinned by test <name>`, by reversal or bisection; not a merge conflict and not a build break) is handed once per (culprit unit, culprit head) to the supervise step as a `train-watch` unit with `data.job = "culprit"`, after the verdict (`kads-train/src/train.rs` `hand_off_culprits`, `kads-train/src/handoff.rs` `culprit`). The brief data: `culprit_unit`, `culprit_branch`, `culprit_head`, `culprit_merge`, `tests`, `train`, `train_base`, `base` (the fix base the next train is cut from, read after a promotion; the repair is queued under it), `bar_log`, `error_excerpt`, `merges`, `configure`, `pending_repairs`, and, with `[repair]` on, `repair_worktree`/`source_head`: a repair checkout at the culprit's merge commit (the train tree with the culprit merged). A verified repair queued from that checkout brings its culprit back to the next train on `base` whatever the unit's status, merged first with the repair applied on top; if the test is pinned on it again the repair is set aside and the same head is not handed off again. The dispatcher picks `prompts/train-sol-culprit.md` on `data.job`; the answer is relayed as one pipeline notice. False: culprits only go to their port job, as before. |
| `[train.handoff].step` | string | `"train-watch"` | Pipeline step the handed-off unit enters. Its role must be a supervise role (`kads-train/src/handoff.rs`). |
| `[train.handoff].configure_file` | string | `""` | Legacy options file whose `-D` lines form the configure command in the brief (`cmake -S . -B build -G Ninja <lines> -DWANT_WASM=<ON\|OFF>`; WASM from the train build's CMakeCache). Empty: no options. Refused together with `configure_args` (`validate.rs`, `handoff_configure`). |
| `[train.handoff].configure_args` | [string] | `[]` | The same `-D` options inline, one `-D...` argument per entry (a non-`-D` entry is refused at config check). Used when set, in place of `configure_file`; the same configure line results from the same lines (`kads-train/src/handoff.rs`, `configure_command`). The zene instance sets it, copied 2026-11-17 from PY `qwen/FIX-CMAKE-ARGS`. |
| `[train.watch]` | table | (absent) | Alerts of the `train-watch` schedule task (`kads-train/src/watch.rs`). Absent: no alerts and no postponed hand-off. Each alert is sent once per occurrence. |
| `[train.watch].running_alert_h` | f64 | `4.0` | Hours a train may run before a notice says it may be stuck. |
| `[train.watch].repeat_blocks` | u32 | `3` | Consecutive refusals of the same reason (train numbers and hashes ignored) before a notice. |
| `[train.watch].postponed_alert_h` | f64 | `6.0` | Hours a train may be postponed before a notice, and before the next train is handed off as a `postponed` unit. |
| `[train.freshness]` | table | (absent) | Conflict forecast of the train (`kads-train/src/forecast.rs`, ported from `qwen/conflict_forecast.py`). Absent, or `enabled` false: no forecast, no reordering, no early train, and a previously merged branch is freshened as before. Read-only git only. |
| `[train.freshness].enabled` | bool | `false` | Turns the forecast on (the Python `FRESHNESS-GATE.json` `enabled`). A table without it is off. The live Python knob file is absent, so the zene instance does not set this. |
| `[train.freshness].order` | bool | `true` | Merge the most exposed candidates first (after the cut to `max_merges`; stable for equal exposure). |
| `[train.freshness].early_train` | bool | `true` | Start a train before `min_candidates`/`max_wait_h` say so, when enough waiting branches are stale. Shown by `kads why --train` as `due: yes, freshness: ...`. |
| `[train.freshness].min_stale` | u32 | `5` | Stale waiting branches needed for an early train. |
| `[train.freshness].min_behind` | u32 | `30` | Commits the fix base must have moved past a branch for it to count as behind. |
| `[train.freshness].min_overlap_files` | u32 | `1` | Files a branch shares with the base's movement needed for it to count as stale. |
| `[train.freshness].min_wait_h` | f64 | `3.0` | Hours the oldest stale branch must have waited (its commit age) before an early train. |
| `[train].freshen_skip_merged` | bool | `false` | A fix branch a train already merged (one of its accepted heads is in the fix base) is not freshened again, so the base is not merged into it (`kads-job/src/run.rs`, `merged_by_train`). Independent of `[train.freshness]`: that table does not turn it on. Absent or false: the base is merged in as before. Python `freshen()` (`qwen/qwenfix.py:1162`) skips always; the zene instance sets it `true` (D-70). |
| `[train].remove_merged_worktrees` | bool | `false` | After a train promotes, remove the worktree of each merged unit when KADS made it (directory name starts with `kads-`). The branch and commits stay; a failure is skipped (D-85). Since D-104 the removal goes through the worktree collector's guards (`kads-train/src/worktree_gc.rs` `remove_worktree`): a tree with uncommitted changes outside the build directory, a detached head on no branch, a process inside it, or a submodule alternates file that borrows from it and cannot be repointed is kept and named in the promotion event's `kept` list. The zene instance sets it `true`. |
| `[train].after_promote` | [string] | (absent) | D-166. Command run once after a train promotes, as an argv list (no shell), in the train worktree while the promoted build tree is still there, after the fix base moves and before the sweep gate activates (`kads-train/src/integrated.rs` `run_hook`). Placeholders: `{base}` the promoted branch (`050/m0-train-52`), `{sha}` its commit, `{worktree}` the train worktree; any other `{name}` is refused by `kads config check`, as is an empty list or a blank program. Output goes to `<train log dir>/after-promote.log`. Its outcome never undoes or fails the promotion: the result is kv `train.after_promote.last` (base, sha, rc, timed_out, finished_at, argv, log) and a `train` event; a failure or timeout adds the last 40 output lines to the event and sends one notice. `kads why --train` shows it, and `kads health` warns (`after_promote`) while the current fix base has no successful run. Example: `["python3", "/home/me/.local/share/zene-bunny-fix/qwen/pin_latest.py", "--train", "{base}"]`. |
| `[train].after_promote_timeout` | duration | `"30m"` | D-166. How long `after_promote` may run; at the limit its process group is killed and the run recorded as timed out (rc 124). Must parse and be above zero. |
| `[resources].ram_floor_gb` | f64 | `6.0` | Free RAM, in GB, that must remain after a new session starts. Used by the `ram_floor` gate. |
| `[resources].ram_floor_gaming_gb` | f64 | `12.0` | RAM floor used while a game is running. |
| `[resources].gaming_command` | [string] | `[]` | Command whose result says whether a game is running (`kads-ui/src/snapshot.rs:42`). Empty disables the gaming floor. |
| `[resources].disk_floor_gb` | f64 | `40.0` | Free disk, in GB, that must remain on `disk_path`. Used by the `disk_floor` gate. |
| `[resources].disk_path` | string | `""` | Path checked against `disk_floor_gb`. Empty uses the repository path (`kads-cli/src/ops_cmds.rs:515`). |
| `[resources].btrfs_metadata_floor_gb` | f64 | `2.0` | D-163, btrfs only: least metadata headroom on the filesystem of `disk_path` (free space in metadata chunks plus the unallocated space divided by the metadata profile's copies, 2 for DUP). Below it the `btrfs_floor` gate stops every new start, a new worktree is not made, the train postpones, `kads health` turns red with the fix `sudo btrfs balance start -dusage=50 -dlimit=10 <mount>`, and one notice is sent per episode; the worktree collector runs in pressure mode. `0` turns it off. Finite, 0 or more. |
| `[resources].btrfs_unallocated_floor_gb` | f64 | `5.0` | D-163, btrfs only: least device space not yet allocated to chunks. Below it, the same as `btrfs_metadata_floor_gb`. `0` turns it off. Finite, 0 or more. On btrfs the free disk every disk gate reads is also `min(statvfs, data free in chunks + unallocated)`; other filesystems read `statvfs` as before (`kads-quota/src/resources/btrfs.rs`). |
| `[resources].network_gate` | bool | `true` | D-176: the live supervisor probes `network_probe_hosts` (resolve, then a TCP connect; all hosts at once, 5 s at most) every `network_probe_every_s` and stores the answer in kv `net.probe`; while the last probe reached none of them the `network` gate holds every new start, `kads why` names it (`network down since <t> (last probe <t>): <host: error; ...>`), a supervisor event marks each change between up and down, and the stall detector sends its notice once the wait outlasts `stall_after`. A probe older than 3 x `network_probe_every_s` + 60 s (no supervisor probing) is ignored. `false` turns probe and gate off. `kads why`, the UI and the MCP tools only read the stored probe; `KADS_RESOURCES` `net=0|1` pins it. |
| `[resources].network_probe_hosts` | [string] | `["api.anthropic.com:443", "api.openai.com:443"]` | D-176: `host:port` pairs (port 1-65535) the network probe tries; any one answering means up, so one provider's own outage does not hold every lane. Must not be empty while `network_gate` is on. |
| `[resources].network_probe_every_s` | u64 | `60` | D-176: least seconds between two network probes. At least 10. |
| `[paths].state_dir` | string | `"state"` | Queue state, relative to the instance directory. |
| `[paths].runs_dir` | string | `"runs"` | Run logs, relative to `state_dir`. |
| `[paths].prompts_dir` | string | `"prompts"` | Prompt templates, relative to the instance directory (`brief.rs:57`). |
| `[paths].legacy_dir` | string | `""` | Directory of the previous pipeline's files. **parsed only**; `import-legacy` takes its path as an argument. |
| `[report].dir` | string | `"docs/kads-reports"` | Directory in the repository that receives fix reports, relative to `repo.path`. |
| `[repair].enabled` | bool | `false` | Master switch for verified train repairs (D-58, `kads-train/src/repair.rs`). False refuses `kads train repair-queue`, the `repair-queue` train action and `repair-checkout`. True requires `sandbox` (`validate.rs`): repair checks run model-written source and never run unjailed (D-64). |
| `[repair].sandbox` | string | `""` | Sandbox profile (`sandboxes.toml`) every repair check runs under (D-64). The profile must be `bwrap` and write `{worktree}`; the repair worktree is its writable tree, and its network follows the profile. Empty runs the checks unjailed, as before D-64. The checks are wrapped as `env -i <bwrap prefix> sh -c 'cd <dir> && <argv>'`. |
| `[repair].env` | table of strings | `{}` | Environment for each jailed check, after the profile's `env.allow` names (D-64). Values are literal, so a path must be readable inside the profile. `TMPDIR` is set per check. Ignored when `sandbox` is empty. |
| `[repair].prep` | [[string]] | `[]` | Argv lists run in the repair worktree before each build (submodule prep and the like). |
| `[repair].build_dir` | string | `"build"` | Build directory under the repair worktree; `cmake --build <dir> --target <targets> -j<build_jobs>`. |
| `[repair].tests_dir` | string | `"build/tests"` | Directory the targeted ctest runs in, under the repair worktree. |
| `[repair].build_jobs` | u32 | `12` | `-j` for the rebuild before a ctest check. |
| `[repair].ctest_jobs` | u32 | `1` | `-j` for the targeted ctest. |
| `[repair].ctest_timeout_s` | u32 | `900` | `--timeout` for the targeted ctest, seconds. |
| `[repair].check_timeout_s` | u64 | `1800` | Timeout for each verification command, seconds. |
| `[repair].gate_checks` | [string] | `[]` | Gate scripts that always run first, in order (relative to the worktree). |
| `[repair].allowed_gates` | [string] | `[]` | Gate scripts a model-supplied `{"kind":"gate","script":...}` check may name. Any other script is refused. |
| `[repair].metadata_files` | [string] | `[]` | Declaration files a repair may change without a ctest (upstream-modification lists and the like). |
| `[repair].docs_prefix` | string | `"docs/"` | Files under this prefix are docs: no ctest needed. |
| `[repair].protected_prefix` | string | `"tests/"` | Files under this prefix whose basename contains a marker are gate enforcement: a repair touching one is refused. |
| `[repair].gate_name_markers` | [string] | `["gate", "ratchet"]` | Basename markers that make a protected file gate enforcement. |
| `[repair].trees_dir` | string | `""` | Directory that holds repair worktrees (`kads train repair-checkout`). Empty refuses checkout. A train or CI hand-off makes the supervisor's checkout here (at the failed train, or the failed CI sha) when `enabled` is true; a supervise session works in it (`data.repair_worktree`, refused unless it is under this directory). |
| `[repair].review_step` | string | `""` | Pipeline step a verified repair is reviewed at before any train applies it (stream/train, `kads-train/src/review.rs`). Set: the repair is stored as `review`, a unit enters this step, and the `train-watch` job reads the verdict back: `accept` makes it `pending`, anything else `rejected` and returns it to the supervisor (`data.job = "repair-rejected"`). Empty: a verified repair is `pending` at once (D-58). Must name a step. |
| `[repair].max_review_rounds` | u32 | `3` | Rejections per failed train before the next rejected repair is held and a person is notified. |

A repair's checks are structured: `{"kind":"gate","script":"<allowed>"}` or `{"kind":"ctest","regex":"<non-empty>","targets":["<binary>", ...]}`. Any other kind, an unknown field or an empty regex is refused. Repairs are stored in the `repairs` table (migration 3) and never deleted.

| `[prompt_vars]` | table of strings | `{}` | Values the prompts read as `vars.<key>`: machine and config paths, commands and limits that are not part of a unit (D-55). `vars.report_dir` is filled from `[report].dir` unless this table sets it. Example: `pipeline_root = "/srv/pipeline"`, read in a template as `{{ vars.pipeline_root }}`. Keys are free; every value is a string. Parsed by `kads-core/src/config/repo.rs` and exposed by `kads-core/src/prompt.rs` `prompt_vars`. |

**Validation**

- `repo.name` and `repo.path` must not be empty.
- Every `[[gate]].row_regex` must compile.

**Example**

```toml
[repo]
name = "zene-studio"
path = "/home/me/src/zene-studio"
base_branch = "main"
fix_base = "050/m0-train-35"

[branches]
bug = "bugs/qwen-{id}"
train = "050/m0-train-{n}"

[[gate]]
name = "all-gates"
command = "bash tests/run-all-gates.sh"
ok_exit = [0, 1, 3]
timeout_s = 7200

[train]
bar_command = "ctest -j{jobs} --timeout 900"
bar_jobs = 8
```

### `[worktree_gc]` (D-104)

The worktree garbage collector. It runs as the `worktree-gc` schedule task (schedule.toml `[[job]]
task = "worktree-gc"`; the job's `every` is the interval, its `enabled` turns the schedule off) and as
`kads worktree gc [--dry-run] [--pressure] [--all] [--json]`. It looks only at direct children of `[repo]
worktree_root` named `kads-*`; the repository, `[train].worktree` and anything under `[repair].trees_dir`
are never touched, nor is any other directory (Python-era `zene-*` trees included). Code:
`crates/kads-train/src/worktree_gc.rs`.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[worktree_gc].enabled` | bool | `false` | Off: the task reports `skipped` and `kads worktree gc` runs only with `--dry-run`. The zene instance sets `true`. |
| `[worktree_gc].idle_hours` | f64 | `24.0` | Hours since a waiting unit's last status change or session start/end after which its build directory is stripped; also the age (newest mtime of the directory, its `.git`, and its admin `HEAD`, `index`, `logs/HEAD`) after which an orphan `kads-*` worktree (no unit names it) is removed whole. |
| `[worktree_gc].strip_build` | bool | `true` | Strip `<worktree>/<build_dir>` of resting and idle units (and of blocked whole removals). |
| `[worktree_gc].remove_terminal` | bool | `true` | Remove the whole worktree of final units (`integrated`, `dropped`, `driver-error`, `no-result`, or merged into another unit) and of accepted units whose head is already in the fix base. Off: those get their build stripped only. |
| `[worktree_gc].remove_orphans` | bool | `true` | Remove a `kads-*` worktree no unit names once it is older than `idle_hours`. |
| `[worktree_gc].build_dir` | string | `"build"` | The build directory inside a worktree. A relative path with no `..`. A build directory that git tracks files in, or that is a symlink, is never stripped. Also used by the train's D-85 removal to ignore build output in its clean check. |
| `[worktree_gc].pressure_margin_gb` | f64 | `10.0` | Disk pressure: free disk on `[resources].disk_path` below `disk_floor_gb` plus this margin. Then the task runs at once, before the cycle's dispatch, whether or not its `every` is due, and the idle age for build stripping is 0. Whole-worktree rules do not change under pressure. |
| `[worktree_gc].pressure_every` | duration | `"10m"` | Shortest time between two pressure runs (the job's own last run is the limiter). |
| `[worktree_gc].runs_keep_days` | f64 | `14.0` | D-164: each collector run also prunes run folders (`<state_dir>/<runs_dir>/*`, the runs directory itself when absolute) whose unit is final (`integrated`, `dropped`, `driver-error`, `no-result`), not live, with no process inside, and with nothing in them modified for this many days. Kept: files of at most 1 MiB with a text extension (`json`, `jsonl`, `md`, `txt`, `log`, `toml`, `yaml`, `yml`, `patch`, `diff`, `csv`, `xml`, `html`) or with no extension and no NUL byte in their first 8 KiB. Every other file and symlink is deleted with `std::fs::remove_file` (never a shell `rm`), then the directories left empty; the folder stays. A folder that names no unit is never touched. One `housekeeping` event per run. `0` turns it off. Code: `crates/kads-train/src/runs_gc.rs`. |
| `[worktree_gc].repair_trees_keep_hours` | f64 | `0.0` | D-180: each collector run also removes repair checkouts under `[repair] trees_dir` (made by `kads train repair-checkout`, one per attempt, ~1 GB each, never removed before). A tree goes only when: it is a linked git worktree; nothing in it or its git admin files (HEAD, index, reflog) changed for this many hours and no process works in it; it has no uncommitted change outside `build_dir`; no repair recorded from it is still in `review`; and each of its own commits (from the revision in its name `<rev>-<stamp>`, else its merge base with the fix base, to HEAD) is already in the current fix base or on the branch of a repair recorded from it (`git cherry`). Removal: alternates repointed, `git worktree remove --force`, `git worktree prune`. The repository and the train worktree are never touched. One `housekeeping` event per tree. `0` turns it off. Code: `crates/kads-train/src/repair_trees_gc.rs`. |

The state -> action table (`class_of`). A directory several units name takes the most protected class.

| Unit state | Class | Action |
|---|---|---|
| a running session row, an in-flight dispatch (`supervisor.in_flight`), status `fixing`, `reviewing`, `negctl`, step state `running`, or any process whose working directory is inside the tree | live | none, ever |
| `in-qa`, `feature-verify`, `integrating` | keep | none (pressure included) |
| `waiting`, `queued`, `retry`, `precheck`, `rework`, `escalated`, `port-pending`, `integration-request`, `blocked-build`, `blocked-diagnostic`, `build-failed` | idle | strip build once idle past `idle_hours` (at once under pressure) |
| `accepted`, `held`, `human-queue`, `parked`, `deferred`, `frontier-exhausted`, `budget-exhausted` | rest | strip build |
| `integrated`, `dropped`, `driver-error`, `no-result`, `merged_into` set; `accepted` with its head in the fix base | done | remove the worktree |
| no unit | orphan | remove past `idle_hours`; under pressure younger ones get their build stripped |

A whole removal happens only when the directory is a linked git worktree, `git status` shows nothing
outside the build directory (tracked, untracked, or inside a submodule), its head is on a branch (or
contained in one), and no process runs in it. Before `git worktree remove --force` (forced only after
those checks; git refuses a tree with submodules otherwise) every `objects/info/alternates` file in the
common git directory (its own, `modules/**`, `worktrees/*/modules/**`) that points into the victim's
module store is repointed at `<common>/modules/<path>/objects`, backed up as `alternates.kads-gc.bak`, and
verified with `git ls-tree -r HEAD` in the borrowing store; a line that points elsewhere into the victim,
or a store that does not verify (all files restored), keeps the worktree and strips only its build. Then
`git worktree prune`. A blocked removal falls back to stripping the build. Every action is a
`housekeeping` event from actor `worktree-gc` with `bytes_freed` (allocated blocks, measured before
acting), shown by `kads log`.

**Example**

```toml
[worktree_gc]
enabled = true
idle_hours = 24.0
pressure_margin_gb = 15.0
```

### `[build_pool]` (D-66)

The build-slot pool: the parallelism each build session gets, and how many builds run at once. Values
are the Python pool's (`bunny/jobserver.py`). Absent table: no build gate, no pool, no build environment.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[build_pool].tokens` | u32 | `4` | Extra make jobs the builds share. Under memory pressure the target is `tokens` minus one per `reserve_gb_per_token` of shortfall below `min_free_gb`. |
| `[build_pool].max_builds` | u32 | `2` | Builds that may run at once. A build is a fix-role session, a review session on a lane whose `flags` include `build`, or the merge train. The `build_pool` dispatch gate refuses a build that would exceed it. |
| `[build_pool].max_jobs` | u32 | `6` | Total jobs across the pool (`max_builds` plus `tokens`). The fixed per-build parallelism is `max_jobs / max_builds`. |
| `[build_pool].min_free_gb` | f64 | `4.0` | Free memory the pool keeps. |
| `[build_pool].reserve_gb_per_token` | f64 | `1.0` | Memory one token is worth under pressure. Must be above zero. |
| `[build_pool].nice` | u32 | `10` | Parsed only (see the appendix). |

Each build session is started with `MAKEFLAGS=-j<n>` and `CMAKE_BUILD_PARALLEL_LEVEL=<n>`, where `n` is one
job plus the tokens it borrows from the pool. A value the session already has wins. The pool is updated each
supervisor cycle and lends nothing until it is ready, which is the first cycle with no build running.

Validation: `max_builds >= 1`; `max_jobs >= max_builds`; `tokens <= max_jobs - max_builds`; `min_free_gb` is
finite and not negative; `reserve_gb_per_token > 0`; `nice` is 0 to 19. Python clamped out-of-range values
silently; KADS refuses them.

Not ported: the make FIFO jobserver and the command shims (TRACEABILITY F-041). The merge train's bar still
takes its parallelism from `[train].bar_jobs`, not from the pool.

**Example**

```toml
[build_pool]
tokens = 4
max_builds = 2
max_jobs = 6
min_free_gb = 4.0
reserve_gb_per_token = 1.0
nice = 10
```

---

## lanes.toml

The worker lanes. Each `[[lane]]` is one slot that takes units (fix work or review work) and runs
a session for each one. A lane's `when` expression, its gates and its account decide whether it
starts. See the **Gates** section.

**`lanes.d/` (D-120).** Every `*.toml` file under `lanes.d/` in the home (subdirectories included,
hidden names skipped) holds more `[[lane]]` tables and nothing else. They load after `lanes.toml`, files
in path order, and count as one lane list: names are unique across all of them, and an error in an
include is reported at its own file and line. They are hot-reloaded like the other files. `kads lane
enable|disable|set|remove <name>` edits the file that holds the lane; `kads lane add` writes lanes.toml.
The usual split is `lanes.toml` for the lanes that run and `lanes.d/disabled.toml` for lanes kept for later.

**Keys with no effect (D-120).** In single-queue mode (`[queue] mode = "single"`) `max_pct` and
`[global].reserved` are not read, and `urgent_only` no longer filters units (it still lets the lane start
past an account brake). `any_tier = true` on a lane with no `tiers` list does nothing in any mode. The
loader warns about each of these on enabled lanes (`kads config check`, doctor rule `config`). `kind`,
`tiers` and `[any_tier]` are still read: banded lanes filter by `kind`, the CI watch finds CI lanes by it,
`when` reads `lane.kind`; `tiers` filters tiered units in either mode.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[lane]]`.name | string | **required** | Lane name. Unique across the file. Used in every reference to the lane. |
| `[[lane]]`.enabled | bool | `true` | `false` removes the lane from dispatch (gate `enabled`). |
| `[[lane]]`.kind | enum | `any` | Which unit kinds the lane takes: `feature`, `bug`, `ci`, `integration`, `any`. `feature` takes feature units. `bug` takes bug, claim and test-fix units. `ci` takes units marked `ci`. `integration` takes port, integration and doctor units. `any` takes all (`kads-core/src/model.rs`, `LaneKind::accepts`). |
| `[[lane]]`.role | enum | `fix` | `fix` lanes run implementation sessions. `review` lanes run independent reviews of units waiting in review (D-08). |
| `[[lane]]`.roles | array of strings | unset | Roles this lane serves (D-28). Each name must be a `[[role]]` in roles.toml. Unset: every work role for `role = "fix"`, every review role for `role = "review"` (`ConfigSet::lane_roles`). |
| `[[lane]]`.runner | table | unset | Which model or pairing runs the lane. Exactly one of `pairing` or `model` must be set when it is given. Required when the lane serves a classic role (a `builtin:*` engine). A lane without a runner serves generic roles and runs their agents (DESIGN-ROLES D-39). |
| `[[lane]]`.runner.pairing | string | unset | Name of a `[pairing.<name>]` in pairings.toml. The lane runs a lead and a worker. |
| `[[lane]]`.runner.model | string | unset | Id of a `[[model]]` in providers.toml. The lane runs one model. |
| `[[lane]]`.runner.effort | enum | unset | `low`, `medium`, `high`, `xhigh`, `max`. Used with `model` only. |
| `[[lane]]`.account | string | unset | Account the lane runs under (accounts.toml). Required when any of the lane's models is served by a `claude` adapter. Must be on the provider that serves the lane's models. Unset: the session account is resolved from the agent and provider (D-56, see **Session accounts**). |
| `[[lane]]`.tiers | [string] | `[]` | Tier names (tiers.toml) this lane takes. Empty means any tier. A unit with no tier is taken only by a lane that sets `max_pct` or `urgent_only` (D-17). |
| `[[lane]]`.slot_group | string | `""` | Lanes that share a non-empty value share one slot budget (gate `slot_group`). |
| `[[lane]]`.max_open | u32 | `1` | Most units this lane may hold open at once (gate `max_open`). `0` means unlimited: the lane has no per-lane cap and only the global caps apply (D-50). `kads doctor` reports the lanes that still have a per-lane cap (rule `per-lane-caps`). |
| `[[lane]]`.holds_slot_in_review | bool | `false` | When true, a unit waiting in review counts toward this lane's `max_open` and `slot_group` occupancy (D-01). |
| `[[lane]]`.priority | i64 | `50` | Lanes are evaluated in ascending priority; ties go to the lane dispatched longest ago, then to config order (`kads-dispatch/src/engine.rs:167`). A lane evaluated earlier claims units first (gate `claim_conflict`). Lanes with a `cost_rank` are evaluated before this order (D-49). |
| `[[lane]]`.cost_rank | i32 | unset | Cheapness of the lane (D-49). Lanes are evaluated in ascending `cost_rank`; a lane without one is evaluated after every ranked lane, then `priority` and last dispatch decide as before. When no lane sets it, the order is unchanged. The cheapest capable lane therefore takes the unit first. `kads why <lane>` shows it. |
| `[[lane]]`.any_tier | bool | `false` | The tier filter (D-17) is skipped for units whose tier is in the `[any_tier]` set of policy.toml, when the lane also accepts the unit's kind (D-49). Kind, `urgent_only`, `max_pct`, deps and policies still apply. A unit outside that set is still filtered by `tiers`. `kads plan` and `kads why --unit` say when a start used it. |
| `[[lane]]`.band | string | unset | D-95. The `[[band]]` (policy.toml) this lane works for. A banded lane takes the units of its band and runs inside the band's slots; with `flags = ["band_exempt"]` it takes its band's units but is not counted in, or held by, the band's slots (the CI and port lanes; the global cap still applies). In single-queue mode a banded lane keeps its `kind` filter. Unbanded lanes, and instances with no `[[band]]`, behave as before. |
| `[[lane]]`.needs.ram_gb | f64 | `3.0` | RAM, in GB, a session on this lane needs (gate `ram_floor`). |
| `[[lane]]`.needs.disk_gb | f64 | `0.0` | Disk, in GB, a session on this lane needs (gate `disk_floor`). |
| `[[lane]]`.when | expression | `""` | Condition that must be true for the lane to run. Empty is always true. Grammar in **Condition expressions**. |
| `[[lane]]`.flags | [string] | `[]` | Free labels. Read in expressions as `lane.<flag>` and matched by policy scopes (D-13). The example uses `difficulty_ladder` and `terra_downtime`. A review lane flagged `build` counts against `[build_pool].max_builds` (D-66). `overflow` (D-121) marks a `when` fallback lane as the overflow band: it runs only while its `when` holds, after every banded lane, outside every band's share; with bands on, an enabled unbanded lane with a `when` and without this flag is a load warning. The admission redesign (WP-A) gives the flag its ordering and cap effect; until then it is the declaration. |
| `[[lane]]`.max_pct | f64 | unset | Takes only units whose difficulty `pct` is at or below this value. Unit `pct` defaults to 0.5. Must be within 0..=1. Also admits untiered units (D-17). |
| `[[lane]]`.urgent_only | bool | `false` | Takes only units marked urgent. |
| `[[lane]]`.max_new_units | u32 | unset | Most new units this lane may start. Once reached, the lane takes no new unit, but rework it already holds is still allowed (gate `max_open`, D-13). |
| `[[lane]]`.note | string | `""` | Free text for people. Documentation only: no gate reads it. `kads lane show` prints it, and `kads why <lane>` prints it as a `note:` line under the header. |
| `[[lane]]`.subagent | [[array]] | `[]` | D-122. Subagents the lane's driver may start itself in a fix session. Only on a lane whose runner is one `model` (a solo driver) and that serves a work role, or (D-158) on a lane with no runner that serves only supervise roles whose agents run one model: that agent drives, in every session of the step, or (D-174) on a lane that serves only review roles and whose runner is one `model` on a `claude` adapter: its review sessions get Claude subagents with read-only tools (no delegates; `Edit`/`Write` in `tools` is an error). See **Solo drivers and subagents** below. |
| `[[lane]]`.driver_prompt | string | unset | D-126. Prompt file (relative to the home) appended to the fix brief (on a review lane, D-174: the review brief) of a lane with subagents: when and how the driver delegates. `{subagents}` in it is replaced by one line per subagent (name, model, effort, and for an OpenCode driver the tool name and call budget; a subagent that cannot run this session is listed as unavailable with the reason). Unset: only that list is appended, under `## Subagents`. A warning when set on a lane with no subagents. |
| `[[lane]]`.review_fixers | [string] | unset | D-169. A review lane with this list takes only units whose fixer it names. The fixer is the model of the unit's latest fix session (`data.fixer_model`, the agent of its latest `runs` row with role `fix`; a pairing label stands for the pairing's lead model). An entry names the fixer by its model family (D-107: providers.toml `family`, else derived from the id), or by its model id without the route, whole or up to a `-`: `claude-opus` names `claude-opus-5-5` but not `claude-haiku-5-5`, `deepseek` names every DeepSeek route, `glm` every GLM one, `anthropic` (the zene family) every Claude model. A unit with no recorded fixer is taken only by lanes without the key. Unset: every fixer, as before. An empty list, or the key on a lane that serves no review role, is an error; an entry that names no providers.toml model is a warning. The family rule (D-107) still applies. See **Review routing** below. |
| `[[lane]]`.review_independence | string | `"all"` | D-172. What the family rule (D-107) compares for this review lane. `"all"`: every model that fixed the branch (`data.fix_models`: subagents and earlier rounds included). `"lead"`: only the latest fix session's driver (`data.fixer_model`; a pairing is its lead), so a model the fixer used as a subagent does not bar its family from reviewing the lead's work. The lead's own family is always barred. Another value, or the key on a lane that serves no review role, is an error. |
| `[[lane]]`.spot_check | table | unset | D-170. `{ pct = 20, by = "sol-qa" }` on a review lane: after this lane accepts a unit, the accept is sampled with probability `pct` percent (deterministic: SHA-256 of `<unit>#<round>`, `kads_core::config::spot_sample`). A sampled accept is recorded but not accepted: the unit goes back to QA and only lane `by` may review it; that second verdict is final. `pct` is 0..=100; `by` must be another lane that serves a review role (errors otherwise); a disabled `by` is a warning, since sampled units wait for it. See **Review routing** below. |
| `[[lane]]`.autocompact | u64 | unset | D-171. Claude Code's auto-compact window for this lane's sessions, in tokens: the claude adapter passes `--autocompact=<n>` to the `claude` CLI (and `HAIKU_AUTOCOMPACT` to a wrapper such as haiku-exec). The CLI takes at least 100000 (claude 2.1.332), so a smaller value is an error, as is the key on a lane whose runner is not one model on a `claude` adapter (a pairing sets `autocompact` on its profiles, which now reach the CLI the same way). Unset: the CLI's default window. |

**Review routing (D-169) and spot checks (D-170).** A review lane chooses among the units waiting
for review with these filters, in order (`kads-dispatch/src/strength.rs` `review_bar`, engine
`select_review`):

1. A unit awaiting a spot check (`data.spot_check.by`) is that lane's alone; every other review lane
   skips it ("N awaiting spot check by sol-qa").
2. The family rule (D-107): never a lane of a family that fixed the unit. It binds the spot checker too.
3. `review_fixers` (D-169): a lane with the list skips a unit whose fixer it does not name ("N excluded:
   fixer X not in review_fixers"). Not applied to the spot checker's pending unit.
4. Routing (D-169): a lane without `review_fixers` leaves a unit to a lane whose list names the unit's
   fixer (and that the rules above allow) while that routed lane can start: it passes its own gates
   (`ROUTE_GATES`: enabled, pause windows and holds, `max_open`, model slots, account, weekly reserve,
   brake, quota windows, pace, rests, schedule blocks) and is inside its `when`, with this tick's starts
   counted ("N left to routed reviewer vibe-qa"). When every routed lane is blocked, full, resting,
   disabled or outside its `when`, the unit is any review lane's again. The shared caps, memory and
   disk do not count, since they hold every lane alike.

So priority alone does not route: a routed lane evaluated first takes one unit a tick, and an unrouted
lane after it would take the next unit of the same fixer. Rule 4 is the preference; `priority` only
orders the evaluation. A routed lane should not carry the `overflow` flag (D-144: an overflow review lane
waits whenever a main review lane started a review that tick).

A spot check (D-170). After lane L (with `spot_check`) accepts unit U at round r, and
`spot_sample(U, r) < pct`, and the `by` lane may review U under D-107 (else no spot check is due: it
could never be given): the head is kept, the first review is written to `reviews` (its own stage,
`decision = "spot-check"`, `spot_check.sampled_for`), `data.spot_check` records the `by` lane and the
first lane, model and verdict, a `verdict` event says so, and U goes back to `in-qa` (or
`feature-verify`) with reason `awaiting spot check by <by>`. Nothing is written to the accepted ledger,
so the merge train never sees U (its candidates are accepted rows whose unit is `accepted`), and U
counts in the review backlog (`review_backlog`). The `by` lane reviews blind (the sampled accept is left
out of its brief's earlier reviews). Its verdict is final: an accept commits the accepted row as usual,
REWORK sends U back to the fix lane, REJECT escalates. Its `reviews` row has stage `spot-check` and
`spot_check = { first_lane, first_model, first_verdict, overturned, ... }` (`overturned`: REWORK or
REJECT; a QA-ERROR is not); `data.spot_check_done` keeps the same. A unit whose `by` lane is down simply
waits: `kads why <unit>` and the task card say "awaiting spot check by <by>", and doctor rule
`review-coverage` reports it when the `by` lane is disabled. `kads stats` prints **SPOT CHECKS BY FIRST
REVIEWER**: per first lane and model, accepts sampled, checked, upheld, overturned, other, pending and the
overturn rate.

**Solo drivers and subagents (D-122..D-127).** A solo lane runs one driver model, which hands bounded
work to weaker models itself, in place of a KADS-run lead/worker duet. Each `[[lane.subagent]]`:

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | **required** | Letters, digits, `-`, `_`; unique on the lane. The Claude agent name (`subagent_type`), or the delegate tool `delegate_<name>` (`-` becomes `_`) for a delegate (an OpenCode driver's subagent, or a Claude driver's non-Anthropic one, D-150; Claude sees it as `mcp__kads_delegate__delegate_<name>`). |
| `runner` | table | **required** | `{ model = "...", effort = "..." }`. A `pairing` is refused. Under an OpenCode driver the model must be served by a `claude` adapter. Under a Claude driver it is a Claude subagent when its provider's adapter is `claude`, else a delegate (D-150) on an `opencode`, `vibe` or `codex` adapter. |
| `description` | string | generated | What the driver reads about it (the agent description, the delegate tool description). Empty: "<model> at <effort> effort: bounded, well-specified edit or search tasks". |
| `prompt` | string or [string] | `[]` | Prompt files, joined: the subagent's standing instructions (the agent's prompt; the start of every delegate session's prompt, before `## Task from the driver`). |
| `tools` | [string] | lean write set | Tools the subagent gets. Empty: `Read, Edit, Write, Bash, Grep, Glob, WebSearch, WebFetch` (never the Agent tool, so subagents do not nest). On a review lane (D-174) empty means `Read, Bash, WebSearch, WebFetch`, and naming `Edit`, `Write`, `MultiEdit` or `NotebookEdit` is a config error (a review session also strips them at run time). |
| `max_calls` | u32 | `5` | Starts (Claude driver) or delegate calls (OpenCode driver) per session; stated in the driver prompt. Claude: the Agent hook (`kads agent-budget`) refuses a start past it with "budget spent ... do the work yourself". OpenCode: a call past it gets the same answer. At least 1. |
| `timeout_s` | u64 | `1200` | Seconds one delegate call may run (delegates): the delegate session's wall limit (the provider jail's own `limits.wall` when shorter) and, plus 120 s, the MCP request timeout the driver is given (OpenCode: the server's `timeout`; Claude: the server's `timeout` in `<run>/delegate-mcp.json`). The driver prints nothing while it waits, so `timeout_s + 180` must not exceed the driver provider's `quiet_s` (config error). |
| `account` | string | resolved | Account of a delegate session (delegates). Unset: the lane's account when it is on the subagent model's provider, else that provider's `default_account`; at session start an unavailable account moves to its first available accounts.toml failover (D-145). A Claude driver's Claude subagents run in its own session and process, under the lane's account: setting another one is an error. |
| `exception` | string | unset | Name of a providers.toml `[[subagent_exception]]` that allows this subagent although it is not strictly weaker than the driver (D-123). Must name exactly this driver model and subagent model. |

What a session gets:

- **Claude driver** (`claude` adapter). The tool list gains `Agent` (the lean write set plus `Agent`
  when the request names no tools); `<run>/agents.json` defines one agent per subagent (`description`,
  `prompt`, `model`, `effort`, `tools`) and is passed with `--agents <file>`; every built-in agent type
  (`claude`, `claude-code-guide`, `Explore`, `fork`, `general-purpose`, `Plan`, `statusline-setup`,
  `web-fetch`) is denied with one argument `--disallowedTools=Agent(claude),...` (a built-in would run on
  the driver's model or an unconfigured one). `<run>/solo-settings.json` (`--settings`) holds a
  PreToolUse hook on `Agent|Task` that runs `kads agent-budget --state <run>/agent-budget.json --limit
  <name>=<max_calls> ...`: it refuses (exit 2, reason to the driver; `|| exit 2` makes a hook that cannot run refuse too) any agent type that is not a
  configured subagent, so an agent type added by a later CLI fails closed, and a start past the
  subagent's `max_calls` (the hook's state is in the run directory, which the driver can write, so after
  the session the starts in the stream are compared with each budget and a breach is a pipeline notice);
  the same file sets `CLAUDE_CODE_DISABLE_CLAUDE_MDS`,
  `CLAUDE_CODE_DISABLE_AUTO_MEMORY` and `autoMemoryEnabled = false`. `--agents` is ignored under
  `--safe-mode` (claude 2.1.330), so the adapter replaces `--safe-mode` with `--disable-slash-commands`
  and the session passes `--setting-sources ""`: no settings file of the worktree (`.claude/`) or the
  login is read, so their hooks do not run (checked: a `.claude/settings.local.json` hook did not fire, a
  CLAUDE.md instruction was not followed). The driver model's `cost_cap_usd`, when set, is passed as
  `--max-budget-usd` and bounds the whole session, subagents included. A subagent that cannot run at
  start (its model or provider rests, or the account is blocked) is left out and listed as unavailable;
  with none left the session runs as a plain solo session (no Agent tool, `--safe-mode` kept).
- **Claude driver with delegates** (D-150). A Claude driver's subagent whose model is not on a `claude`
  provider (DeepSeek on `mistral-vibe` or `opencode-go`) cannot be a Claude Code agent, so it is a
  delegate, run by the same broker as an OpenCode driver's (below): its own runner (provider command,
  jail, account, effort, `timeout_s` wall), `max_calls`, `<run>/delegate/calls.jsonl`. The relay is
  given to `claude` as one more MCP config, `--mcp-config=<run>/delegate-mcp.json` (one `=` argument;
  claude merges it with a `--mcp-config` in the provider command, `--strict-mcp-config` included), a
  stdio server `kads_delegate` running `kads delegate-relay --socket <run>/delegate.sock` with
  `timeout` (ms, `timeout_s` + 120 s) and `alwaysLoad = true` (claude 2.1.331's server schema: the
  tools stay in the prompt instead of behind tool search). Its tools are allowed with
  `--allowedTools=mcp__kads_delegate__delegate_<name>,...`. The driver prompt lists each delegate as
  a tool. Its Claude subagents stay native (`--agents`, the budget hook counts only them). A Claude
  driver with only delegates gets no Agent tool and no `--agents`. `KADS_BIN` is set, so the provider
  jail mounts the `kads` binary read-only for the relay; the socket is in the run directory, which the
  jail binds read-write.
- **Codex driver on a supervise lane** (D-158). A runner-less lane serving only supervise roles (the
  train supervisor, Sol on `codex exec`) may name subagents; the driver is the roles' one agent model
  (`kads-cli/src/runners.rs` `build_agent_runner_on`). A Codex driver's subagents are all delegates
  (on `codex`, `vibe` or `opencode`), given to `codex` as `-c mcp_servers.kads_delegate.command=...`,
  `.args=["delegate-relay","--socket","<run>/delegate.sock"]`, `.tool_timeout_sec=<timeout_s + 120>`
  and `.startup_timeout_sec=30`. Every session of the step gets them (not only an implementation
  run), the delegate works in the session's checkout (its repair checkout) and may edit it, and a
  delegate never gets the driver's MCP token. The quiet limit is the role's `heartbeat`:
  `timeout_s + 180` must not exceed it (config error). Each call is a `sessions` row (purpose
  `subagent:<name>`, with its tokens) and a line of `<run>/delegate/calls.jsonl`.
- **Review lanes (D-174).** A lane that serves only review roles (`role = "review"`, or `roles` all of
  kind `review`) whose runner is one `model` on a `claude` adapter may name `[[lane.subagent]]`, so the
  reviewer (Sonnet, say) hands the menial evidence gathering (reading files and logs, running builds and
  tests, collecting diffs) to cheaper Claude models (Haiku) and gives the verdict itself. Its review
  sessions (role `review`, purpose `review`, `kads-job/src/solo.rs` `SoloRunner::review_sessions`) get
  the Claude driver's subagents as above (`--agents`, the budget hook, the built-ins denied), with these
  differences: each subagent's tools are `Read, Bash, WebSearch, WebFetch` when it names none
  (`REVIEW_SUB_TOOLS`), `Edit`/`Write`/`MultiEdit`/`NotebookEdit` are removed from a list it names (and
  refused by config), Grep and Glob are not added (an instance's `--disallowedTools Grep,Glob` still
  holds), and a subagent with no `prompt` or `description` gets a review-shaped default (gather evidence,
  edit nothing, give no verdict). The driver keeps the tools and write mode it has without subagents
  (the adapter's read set, or the write set when `[policy.review.small_fix]` is on), plus `Agent`. The
  lane's `driver_prompt` (or the bare `## Subagents` list) is appended to the review brief. Only Claude
  subagents on the driver's provider: a subagent on another adapter (a delegate) is a config error, and a
  driver on another adapter is too. The D-123 strength rule holds. The verdict is read from the driver's
  answer exactly as before; `<run>/subagents.json` is written as for a fix session and read only for
  accounting: each subagent that ran is a finished `sessions` row (role `review`, purpose
  `subagent:<name>`, so `kads usage` counts it as verification), its limits are settled as in a fix
  session, and a `supervisor` event names what ran (source `review`). Nothing is added to the unit's
  `data.fix_models` (D-107): a reviewer's helper did not fix the branch. As in a fix session, a limit
  that came while a subagent ran does not void a driver that finished with its answer. A review lane's
  other sessions, and review sessions on any other lane, run the driver alone as before.
- **Only the implementation run.** On a work lane, subagents are offered only in a fix session's
  implementation run (`purpose = "implementation"`, write mode). A diagnostic or any read-only session on a solo lane runs
  the driver alone, with its own tools and write mode, and writes no report.
- **OpenCode driver** (`opencode` adapter). OpenCode cannot run Claude models on the Claude plan, so
  each subagent is a tool `delegate_<name>` of a local MCP server `kads_delegate`, added to the
  provider's `OPENCODE_CONFIG_CONTENT` (its `permission` block, `"task": "deny"` included, is kept):
  `kads delegate-relay --socket <run>/delegate.sock`. The relay holds no config or login; it passes each
  call to a broker thread of the KADS process running the session, which runs the subagent's model
  through its own runner (its provider's command and jail, the account above, the subagent's effort) in
  the same worktree, with the session's environment (the build pool's `MAKEFLAGS`), one call at a time: a
  second call while one runs is answered at once ("another delegate call is still running"), so nothing
  runs after the driver gave up on it (the relay answers each call on its own thread, so the overlap
  reaches the broker). A call is also refused when the driver's silence so far plus `timeout_s` plus 180 s
  would pass the driver provider's `quiet_s` (two calls chained in one code-mode step). A relay connection that sends nothing within 10 s is dropped, and
  when the driver's run ends (or panics, or the session is cancelled) the broker stops and a running
  delegate is cancelled. The `kads` binary is mounted read-only into the driver's jail
  (`KADS_BIN`). Each call is a directory `<run>/delegate/NN-<name>/` (its `prompt.md` and session files)
  and a line of `<run>/delegate/calls.jsonl` (`n`, `name`, `model`, `account`, `outcome`, `minutes`,
  `usage`, `session`, `dir`, `task_chars`). The socket path must fit in 100 bytes; when it does not, or
  the socket cannot be bound, the session runs with every subagent listed as unavailable.
- **Limits.** A subagent or delegate that hits a usage limit never fails the driver's session. A delegate
  answers "<model> unavailable until <time> (usage limit). Do the work yourself." and refuses later calls.
  For a Claude driver, a subagent's failed task with limit words, or a rejected rate-limit event that
  came while it ran, is put on the model of the subagent that was running (never on another one); when
  the adapter made the session a limit but the driver finished on its own and the limit names a window,
  the session counts (any limit type; `seven_day_*` and `five_hour_*` types keep their window; a limit
  that names no configured subagent is settled on the driver's model). Either way the limit is settled after the session as any session limit of that
  account and model (`record_session_limit`, D-109..D-111): a plan or window limit blocks the account
  for its window unless the account's fresh samples show it is the model's (then only that model rests);
  a rate limit or overload rests the model with backoff. A Claude subagent's limit is usually the
  login's five-hour or weekly window, which the driver's next request would hit too, so the next session
  is not sent onto an exhausted account.
- **Accounting.** Each solo session writes `<run>/subagents.json` (the driver's own usage, each subagent's
  model, account, calls, usage and limit, agent types that should not have started, subagents left out).
  The driver's `sessions` row holds the driver's own tokens and cost (Claude: the driver's entry of the
  final result event's `modelUsage`); every other model the session ran gets a finished row of its own
  (purpose `subagent:<name>`, its account, tokens and cost), so budgets and per-model costs count it; the
  lane health count skips those rows. A `supervisor` event names what ran. Every model the session ran
  goes into the unit's `data.fix_models`, so a reviewer of a subagent's family is not independent (D-107);
  a lane with subagents whose session left no report counts all of them. A session that ended with no
  final `result` (stalled, killed) counts every subagent that started, splits the tokens from the
  subagents' own stream messages (the driver row keeps the rest), and counts every offered subagent in
  the fix models. The report is removed before each session, so it is only ever about that session.
- **Strength and gating.** The lane's strength is its driver's at its effort (D-106): subagents are
  weaker by construction, and a D-123 exception does not raise it. A lane is gated, rested and ranked by
  its driver alone (`lane_models` lists only the driver), so a resting subagent model never holds the
  lane. Review-coverage checks (`kads config check`, doctor `review-coverage`) count the subagents'
  families (`lane_families`).

**Validation**

- Lane names are unique. A repeat is reported at its own line.
- `runner`, when given, sets exactly one of `pairing` or `model`. A lane serving a `builtin:*` role needs one.
- A named `pairing` must exist in pairings.toml. A named `model` must exist as a `[[model]]`.
- A `claude` provider needs `account`. The account must exist and be on a provider that serves the
  lane's models.
- Every name in `tiers` must be a `[[tier]]`, when any tier is defined.
- `max_open` is any `u32`; `0` is unlimited. `max_pct` must be within 0..=1.
- `when` must parse, and every name it reads must start with a known root (see **Condition
  expressions**).
- D-122: a model with `driver = false` (providers.toml) may not drive an enabled lane that serves a work
  role, as a solo `model`, as a pairing's lead, or (on a lane with no runner) as the model of an agent of
  its roles; disabled lanes are not checked, so lanes kept for rollback still load. Such a model may never have subagents.
- D-122..D-124, for every lane with `[[lane.subagent]]`, enabled or not: the runner is one `model` (no
  pairing, not runner-less) on a `claude` or `opencode` adapter; the lane serves a work role (or only
  supervise roles, D-158, or only review roles, D-174: then the driver is on a `claude` adapter, every
  subagent's model is on a `claude` adapter, and no subagent's `tools` names `Edit`, `Write`, `MultiEdit`
  or `NotebookEdit`); subagent
  names are valid and unique; `max_calls` and `timeout_s` at least 1; prompt files and `driver_prompt`
  exist; a subagent runs one model, defined; an OpenCode driver's subagents are on a `claude` adapter; a
  Claude driver's Claude subagents are on the driver's provider and take no other account, and its
  other subagents (delegates, D-150) are on an `opencode`, `vibe` or `codex` adapter; every delegate has
  an account on its own provider (its own, the lane's on that provider, or the provider's default) and
  a `timeout_s` that ends 180 s before the driver provider's `quiet_s`.
- D-123: each subagent's strength at its effort must be strictly below the driver's at the lane's effort
  (`[[model]] strength` / `strength_by_effort`). An unknown strength on either side is an error (the rule
  cannot be checked). A subagent that is not weaker needs `exception = "<name>"` naming a
  `[[subagent_exception]]` whose `driver` and `subagent` are exactly these two models.

**Example**

```toml
# A solo Opus driver that may hand work to Sonnet and Haiku (D-122).
[[lane]]
name = "solo-top-opus"
runner = { model = "claude-opus-5-5", effort = "medium" }
account = "personal"
band = "top"
driver_prompt = "prompts/solo-driver.md"

[[lane.subagent]]
name = "sonnet"
runner = { model = "claude-sonnet-5-5", effort = "high" }
prompt = "prompts/solo-subagent.md"

[[lane.subagent]]
name = "haiku"
runner = { model = "claude-haiku-5-5", effort = "high" }
prompt = "prompts/solo-subagent.md"

# A DeepSeek driver with a Haiku delegate on the personal Claude login (D-123 exception, D-124).
[[lane]]
name = "solo-low-deepseek"
runner = { model = "opencode-go/deepseek-v4.1-flash" }
account = "opencode-go"
band = "bottom"
driver_prompt = "prompts/solo-driver.md"

[[lane.subagent]]
name = "haiku"
runner = { model = "claude-haiku-5-5", effort = "high" }
prompt = "prompts/solo-subagent.md"
account = "personal"
max_calls = 8
exception = "deepseek-haiku"

[[lane]]
name = "duet-features"
kind = "feature"
enabled = true
runner = { pairing = "opus-haiku" }
account = "work"
tiers = ["opus-medium", "opus-xhigh"]
flags = ["terra_downtime"]
holds_slot_in_review = false

[[lane]]
name = "haiku-bugs"
kind = "bug"
enabled = false
runner = { model = "claude-haiku-5-5", effort = "max" }
account = "work"
tiers = ["bug-easy"]
max_pct = 0.35
needs = { ram_gb = 3.0 }
```

---

## providers.toml

How to reach each provider (`[[provider]]`) and which models it serves (`[[model]]`). Lanes,
profiles and tiers refer to models by their `id`.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[provider]]`.name | string | **required** | Provider name, referenced by accounts, models and policy scopes. Unique. |
| `[[provider]]`.adapter | enum | **required** | Driver code. One of `claude`, `opencode`, `codex`, `fake`, `command`, `clef`, `vibe`. `clef` is the local Clef model over HTTP, with no process (see **Adapter clef** below); `vibe` is the Mistral Vibe CLI (see **Adapter vibe** below). |
| `[[provider]]`.command | [string] | `[]` | argv that starts one session. Placeholders are listed in **Command templates**. The prompt always goes on stdin. Required and non-empty when `adapter = "command"`. When the command contains no `{`, the adapter's default tail is used (`adapters/claude.rs:26`, `opencode.rs:30`, `codex.rs:23`, `vibe.rs` `DEFAULT_TAIL`). |
| `[[provider]]`.env | map<string,string> | `{}` | Environment variables set for each session (`adapters/adapter.rs`). |
| `[[provider]]`.default_account | string | unset | Account that a model of this provider is checked against when the lane's own account is not on this provider (`kads-dispatch/src/engine.rs`, `side_accounts`). Must exist in accounts.toml. |
| `[[provider]]`.rest_s | u64 | `900` | Seconds a model rests after provider trouble, before it is tried again (`kads-job/src/run.rs:585-662`). |
| `[[provider]]`.limited_rest_s | u64 | `1800` | Seconds a model rests after the provider reports a usage limit. |
| `[[provider]]`.stall_rest_after | u32 | `3` | D-175. A session stopped by the watchdog for silence (`first_event_s` or `quiet_s`) is killed and is not an attempt; on its own it rests nothing, so the other lanes on the model keep running. Once this many sessions on the same model have stalled within `stall_window_s` (counted from the `sessions` table: state `killed` or `stalled`, detail `Quiet` or `FirstEventTimeout`), the model rests for this provider's `rest_s` (not `limited_rest_s`) and a `rest` event names the count (`crates/kads-job/src/rest_scope.rs` `stall`). Applies to fix, review, diagnostic, generic and supervise sessions alike. `0`: stalls never rest the model; `1`: every stall does. A session past its wall-clock limit (`WallTimeout`) is not counted and still rests the model for `limited_rest_s`, as before. |
| `[[provider]]`.stall_window_s | u64 | `600` | D-175. The window, in seconds, that `stall_rest_after` stalls must fall within (from the first to the last of them, by when they ended). Must be at least 1 when `stall_rest_after` is above 1. |
| `[[provider]]`.first_event_s | u64 | `240` | Watchdog: seconds with no first output before a session is treated as stuck. `0` disables it. |
| `[[provider]]`.quiet_s | u64 | `2700` | Watchdog: seconds with no output after the first event before a session is treated as stuck. `0` disables it. |
| `[[provider]]`.long_notice_h | f64 | `6.0` | Hours after which a running session gets a notice. Each session gets one pipeline-severity Notify event (`supervisor.rs`, `long_session_notices`), sent by the notify hook like any pipeline notice. Nothing is killed. |
| `[[provider]]`.resumable | bool | `true` | Whether a session can be resumed after a restart. `false` starts each run fresh (`adapters/adapter.rs`). |
| `[[provider]]`.url | string | unset (adapter `clef`: `http://127.0.0.1:11434/v1/systemone`) | Adapter `clef` only. The endpoint, `http://host:port/path`. Plain `http` only. Refused when the host is not loopback unless `allow_remote = true`. Other adapters refuse this key. |
| `[[provider]]`.retries | u32 | `4` | Adapter `clef` only. Total POST attempts before the session is an infrastructure outcome (`clef.rs`). `0` is refused. |
| `[[provider]]`.retry_backoff_s | f64 | `3` | Adapter `clef` only. Seconds slept after failed attempt n (1-based) is `retry_backoff_s * n`. Finite, `0` or more. |
| `[[provider]]`.timeout_s | u64 | `300` | Adapter `clef` only. Seconds allowed for each socket operation, also the model-check timeout up to 5 s. `0` is refused. |
| `[[provider]]`.check_model | bool | `true` | Adapter `clef` only. Before each session, `GET /api/tags` must list the model's name before `:` (the model id). Missing or unreachable: infrastructure, "Clef model unavailable". `false` skips the call. |
| `[[provider]]`.allow_remote | bool | `false` | Adapter `clef` only. Allows a non-loopback host in `url`. Off: such a url is refused at config check and at session start. |
| `[[provider]]`.start_gap_s | u64 | unset | D-154. This provider's start gap in seconds (gate `start_gap`); unset: `[global].provider_start_gap_s`; 0: no gap for this provider. At most 3600. |
| `[[provider]]`.unverified | string | `""` | Note saying why this provider's command is not verified yet (for example, a command contract nobody has run). Empty means verified. A non-empty note makes `kads doctor` report an info finding `provider '<name>' is unverified: <note>` for each enabled agent that uses the provider (`kads-cli/src/doctor.rs`). The finding never blocks anything. |
| `[[model]]`.id | string | **required** | Model id, as lanes and profiles refer to it. Unique. |
| `[[model]]`.provider | string | **required** | Name of a `[[provider]]`. Must exist. |
| `[[model]]`.context_cap | u64 | unset | Largest prompt, in tokens, sent to this model. Passed to the adapter as a session cap (`adapters/types.rs`). |
| `[[model]]`.max_requests | u32 | unset | Most model requests one session may make. Passed to the adapter as a session cap. |
| `[[model]]`.slots | u32 | `0` | Concurrent sessions allowed on this model; `0` is unlimited. Running sessions that record this model count, plus starts planned this tick on a lane that runs it. A lane that would go over is refused at gate `model_slots`. |
| `[[model]]`.slots_by_kind | map<string,u32> | `{}` | Per-unit-kind slot limits, for example `{ feature = 0 }` for bug-only models. Keys must be unit kinds: `bug`, `claim`, `feature`, `port`, `integration`, `test-fix`, `doctor`. Checked once a unit is picked: running and planned sessions of that unit's kind on the model count against the limit, and a limit of `0` refuses that kind outright. Refused at gate `model_slots`. |
| `[[model]]`.shared_channel | string | unset | Label for a quota pool that several models share. **parsed only.** |
| `[[model]]`.paid | bool | `false` | Whether the model is paid per token. **parsed only.** |
| `[[model]]`.cost_cap_usd | f64 | unset | Most USD one session may spend. Passed to the adapter as a session cap (`adapters/claude.rs:169`, `opencode.rs:166`). |
| `[[model]]`.price | table | unset | Price in USD per million tokens. Used to cost a session (`adapters/lib.rs:54`). Has the keys below. |
| `[[model]]`.price.input | f64 | **required** when `price` is set | USD per million input tokens. |
| `[[model]]`.price.output | f64 | **required** when `price` is set | USD per million output tokens. |
| `[[model]]`.price.cache_read | f64 | `0.0` | USD per million cache-read tokens. |
| `[[model]]`.price.cache_write | f64 | `0.0` | USD per million cache-write tokens. |
| `[[model]]`.block | [[array]] | `[]` | Windows in which no new session starts on this model. See `[[model.block]]` below. |
| `[[model]]`.lead_min | u32 | `0` | Minutes before a block window at which new starts stop (gate `schedule_block`). |
| `[[model]]`.retired | bool | `false` | `true` refuses every lane that runs this model (gate `provider_resting`). |
| `[[model]]`.family | string | derived | Model family, for example `anthropic` or `openai`. A reviewer is never of the family of any model that fixed the unit (D-107, `kads-dispatch/src/strength.rs`). Empty: derived from the id (`providers.rs` `derive_family`): the route prefix up to the last `/` is dropped, then `gpt-*` is `openai`, anything else its first dash-separated token (`opencode-go/deepseek-v4.1-flash` and `opencode/deepseek-v4.1-flash-free` are `deepseek`, `claude-*` is `claude`, `glm-5.3` is `glm`). Set it when two ids of one vendor must count as one family under another name (the Zene instance writes `anthropic`). |
| `[[model]]`.strength | f64 | unset | Strength score (D-106), for example the Artificial Analysis Intelligence Index. A unit promoted off a lane (its review rounds, retries or checks ran out there) is taken only by a lane whose strength is strictly greater, and only by the next rung of those (D-148). Unset: unknown; a lane with no known strength takes only un-promoted units, and `kads config check` warns about it. At least 0. |
| `[[model]]`.strength_by_effort | table | `{}` | Per-effort strength, for example `{ medium = 61.0, xhigh = 66.0 }`. Keys are efforts (`low` `medium` `high` `xhigh` `max`). An effort not listed uses `strength`. |
| `[[model]]`.coding_index_by_effort | table | `{}` | Artificial Analysis Coding Agent Index per effort (harness-specific coding score, 0-100), for example `{ high = 58.2, max = 55.7 }`. Keys are efforts. Reference only: routing and promotion read `strength` / `strength_by_effort`. |
| `[[model]]`.driver | bool | `true` | D-122. `false`: the model never drives an enabled fix lane (a solo `model` or a pairing's lead); it may only be a subagent (`[[lane.subagent]]`) or a duet worker, or review. The Zene instance marks Haiku so: past 100K context its price rises, so it is used only in a fresh subagent context. |

`[[subagent_exception]]` (D-123): a named exception to the rule that a lane's subagent is strictly weaker
than its driver. Nothing else is loosened: a lane opts in per subagent with `exception = "<name>"`, and the
exception holds only for its two models.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[subagent_exception]]`.name | string | **required** | Unique. What `[[lane.subagent]]`.exception names. |
| `[[subagent_exception]]`.driver | string | **required** | The driver's model id (a `[[model]]`). |
| `[[subagent_exception]]`.subagent | string | **required** | The subagent's model id (a `[[model]]`). |
| `[[subagent_exception]]`.why | string | `""` | Who asked for it and why. |
| `[[model.block]]`.days | string | `"*"` | Days of the block, for example `Mon-Fri`. |
| `[[model.block]]`.from | string | **required** | Start of the block, `HH:MM`. |
| `[[model.block]]`.to | string | **required** | End of the block, `HH:MM`. |
| `[[model.block]]`.tz | string | `"UTC"` | Zone of the block: `UTC`, `local` or `+HH:MM`. |
| `[[model.block]]`.why | string | `""` | Reason, shown in `kads why`. |

**Validation**

- Provider names and model ids are each unique.
- `adapter` must be one of `claude`, `opencode`, `codex`, `fake`, `command`, `clef`, `vibe`.
- `adapter = "command"` needs a non-empty `command`.
- `adapter = "clef"` takes no `command`. Its `url` must be `http://` and loopback unless `allow_remote = true`; `retries` and `timeout_s` at least 1; `retry_backoff_s` finite and 0 or more. The clef-only keys (`url`, `retries`, `retry_backoff_s`, `timeout_s`, `check_model`, `allow_remote`) are refused on any other adapter (`kads-core/src/config/validate.rs` `providers`).
- `default_account`, when set, must exist.
- A model's `provider` must exist.
- Every `[[model.block]]` must parse (days, from, to, tz).
- Keys of `slots_by_kind` must be unit kinds.

**Example**

```toml
[[provider]]
name = "anthropic"
adapter = "claude"
command = ["python3", "/opt/tools/haiku-exec"]

[[provider]]
name = "opencode-go"
adapter = "opencode"
command = ["opencode", "run", "--model", "{model}", "--session", "{resume}"]
quiet_s = 1500

[[model]]
id = "claude-haiku-5-5"
provider = "anthropic"
context_cap = 100000
family = "anthropic"

[[model]]
id = "opencode-go/deepseek-v4.1-flash"
provider = "opencode-go"
paid = true
cost_cap_usd = 3.0
family = "deepseek"
lead_min = 45

[[model.block]]
days = "Mon-Fri"
from = "01:00"
to = "04:00"
tz = "UTC"
why = "DeepSeek peak hours"
```

---

## accounts.toml

Provider logins (`[[account]]`), their brake periods, and the one-way failover edges between them.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[account]]`.name | string | **required** | Account name. 1 to 32 characters: `a-z`, `0-9`, `_` or `-`, starting with `a-z` or `0-9`. Unique. |
| `[[account]]`.provider | string | **required** | Provider this login belongs to. Must exist in providers.toml. |
| `[[account]]`.config_dir | string | `""` | Directory the CLI reads its login from. `~` is expanded. |
| `[[account]]`.enabled | bool | `true` | `false` refuses every lane on this account (gate `account_available`). |
| `[[account]]`.brake_five_hour_pct | f64 | `100.0` | Stop starting non-urgent sessions when the five-hour window reaches this percentage. `100` never brakes. Must be within 0..=100 (gate `account_brake`). |
| `[[account]]`.check_config_dir | bool | `true` | Whether the config directory is checked with the identity (`kads account verify`). Set `false` when the provider has no CLI config directory. |
| `[[account]]`.allow_default_dir | bool | `false` | Allows `config_dir` to be the CLI's default directory, which has no separate profile. |
| `[[account]]`.identity_command | [string] | `[]` | argv that prints the logged-in identity. Run by `kads account verify` and before a session starts (`kads-adapters/src/adapter.rs:326`). |
| `[[account]]`.expect_identity | string | `""` | Identity the account must report. When set, a mismatch fails the session start, and the account gets an identity block (verdict `Identity`) that only `kads account unblock --kind identity` clears (`kads-job/src/run.rs:333`). Empty records the identity without comparing it. |
| `[[account]]`.period | [[array]] | `[]` | Dated brake overrides. See `[[account.period]]` below. |
| `[[account]]`.note | string | `""` | Free text. |
| `[[account.period]]`.start | RFC 3339 | **required** | Start of the period. |
| `[[account.period]]`.end | RFC 3339 | **required** | End of the period. Must be after `start`. |
| `[[account.period]]`.brake_five_hour_pct | f64 | **required** | Five-hour brake inside the period. Takes precedence over the window's `brake_pct` and the account's `brake_five_hour_pct` (`kads-quota/src/admit.rs`, `window_brake`). |
| `[[account.period]]`.allow_full_window_ending_at_end | bool | `false` | When true, a five-hour window that ends at or before `end` may run to 100%. |
| `[[account]]`.protect | [[array]] | `[]` | D-131. Recurring protected hours. See `[[account.protect]]` below. |
| `[[account.protect]]`.days | string | `"*"` | Days the window runs: `Mon-Fri`, `Sat,Sun`, `*` (every day). Same as `[[model.block]]`. |
| `[[account.protect]]`.from | HH:MM | **required** | Start, local time in `tz`. |
| `[[account.protect]]`.to | HH:MM | **required** | End, local time in `tz`; at or before `from` crosses midnight. Must differ from `from`. |
| `[[account.protect]]`.tz | string | `"UTC"` | `UTC`, `local`, `Europe/London` (the UK clock, D-66) or `+HH:MM`. |
| `[[account.protect]]`.why | string | `""` | Free text, shown in the gate reason. |
| `[[account]]`.weekly_reserve | table | unset | D-132. See `[account.weekly_reserve]` below. Needs at least one `[[account.protect]]` window. |
| `[account.weekly_reserve]`.enabled | bool | `true` | `false` keeps the table but turns the reserve off. |
| `[account.weekly_reserve]`.per_protected_hour_pct | f64 | `2.4` | Weekly % the owner uses per protected hour. The default is the work account's measured rate (D-132). With `learn`, the floor until three clean protected days are seen. Must be within 0..=100. |
| `[account.weekly_reserve]`.margin_pct | f64 | `5.0` | Kept at all times, also after the last protected hour before the reset. Must be within 0..=100. |
| `[account.weekly_reserve]`.learn | bool | `true` | Learn the rate: the p75 of the `seven_day` increase per protected hour over the last 14 days, counting only protected intervals in which no KADS session ran on the account (`sessions.account`), with a sample within 30 min of the start and one within 30 min of the end (or the last one inside, if it covers half the interval), and no weekly reset inside. Fewer than three such days: the larger of the configured value and their p75. Learned by the quota-probe job into kv `weekly_rate.<account>`; a stored rate older than two days is ignored. |
| `[[failover]]`.from | string | **required** | Account that is quota-blocked. Must exist. |
| `[[failover]]`.to | string | **required** | Account a session starts on while `from` is quota-blocked. Must exist. Chosen per session start (D-130). |
| `[[failover]]`.note | string | `""` | Free text. |

**Validation**

- Account names are unique and match the pattern above.
- `provider` must exist.
- `brake_five_hour_pct` and every period's bounds must be valid: RFC 3339, `start` before `end`.
- A failover edge needs both accounts to exist, `from` and `to` must differ, and both must be on the
  same provider. Edges may not form a cycle.

**Failover rule.** A session starts on a failover target only when the lane's account is blocked by
a quota verdict: limit, brake, stale sample, infrastructure, reserve, protected hours or weekly
reserve. Identity, disabled and manual blocks do not fail over (`admit.rs`, `is_quota_block`). The
choice is made at every session start (D-130): the lane's own account is used whenever it is
admitted, so once it is available again (for example after its weekly reset) new sessions go back to
it. A running session is never moved. `unit.failover_account` records that a unit once ran on the
target; it is history and is not consulted. A rework resumes its previous session only on the
account that session ran on.

**Protected hours (D-131).** With `[[account.protect]]`, no KADS usage on the account may count in a
five-hour window that overlaps a protected interval, so the owner's own five-hour allowance there is
untouched. New sessions are held by gate `account_protect` (above). As a backstop, a running session
on the account (its own account, or an account its duet side runs on) is cancelled when it reaches
its protect deadline: the active five-hour window's reset (or, with none active, five hours after its
start) if that is before the next protected start, else five hours before that start. The cancel is
clean and not counted (`Killed { Cancelled }`), and a `supervisor` event names the account and rule.
Outside protected hours the account's five-hour window may be used to its limit; the account's
`brake_five_hour_pct` still applies if set below 100.

**Weekly reserve (D-132).** Reserve(now) = `margin_pct` + rate x protected hours between now and the
`seven_day` sample's `resets_at`. New sessions are held by gate `weekly_reserve` once the week's
used % reaches `100 - reserve`. After the last protected hour before the reset only the margin is
kept. `kads quota show` prints the rate (and its source: `configured`, `floor` or `learned`, with the
clean days), the protected hours left and the reserve.

**Example**

```toml
[[account]]
name = "work"
provider = "anthropic"
config_dir = "~/.local/share/ccam/profiles/work"
brake_five_hour_pct = 40.0

[[account.period]]
start = "2026-11-10T09:00:00+00:00"
end = "2026-11-10T17:00:00+00:00"
brake_five_hour_pct = 40.0
allow_full_window_ending_at_end = true

[[account.protect]]
days = "Mon-Fri"
from = "09:00"
to = "17:00"
tz = "Europe/London"

[account.weekly_reserve]
per_protected_hour_pct = 2.4
margin_pct = 5.0
learn = true

[[account]]
name = "opencode-go"
provider = "opencode-go"
check_config_dir = false

[[failover]]
from = "personal"
to = "work"
note = "used only while personal is quota-blocked"
```

---

## quotas.toml

How the queue learns each account's usage: probes read it, windows say which numbers gate which
account, and what a stale number means. Also the autoscaler for fix slots.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[defaults].stale_after_s` | u64 | `900` | A usage sample older than this is stale. |
| `[defaults].on_stale` | enum | `assume_limited` | What a stale sample means when the window does not set its own. `assume_ok` admits the account. `assume_limited` blocks it (verdict `Stale`). `use_last` (D-81) uses the stale sample's numbers as if fresh for the limit and the brake, so staleness alone never blocks; a sample over the limit or the brake still decides, and the dispatch explanation says `stale sample (age Xm) used as last known`. With no sample at all, `use_last` is no verdict. |
| `[defaults].limit_pct` | f64 | `100.0` | Usage percentage at which a window counts as limited. A window's own `limit_pct` overrides it. |
| `[defaults].poll_s` | u64 | `300` | Minimum seconds between two polls of a probe. **parsed only.** |
| `[defaults].max_age_s` | u64 | `600` | Samples older than this are dropped. **parsed only.** |
| `[defaults].dead_after_polls` | u32 | `3` | D-112. A window with a brake below 100 in force or its own `limit_pct` below 100, whose newest sample is older than this many intervals of its probe (`[[probe]].every` of the window's `probe`), reads as `assume_limited` whatever its `on_stale`, and the quota-probe job sends one pipeline notice ("quota probe '<name>' looks dead") and logs its recovery. Catches a stopped usage monitor within ~30 min at `every = "10m"`. 0 turns the rule off. Windows without a probe or with no sample yet are not affected. |
| `[defaults].model_limit_margin_pct` | f64 | `20.0` | D-110. A plan limit a session reports while every fresh sample (within `stale_after_s`, before its reset) of the window it names (every window of the account when it names none) is below `limit_pct - margin` is the model's limit: only the model rests until the reset, the account is not blocked and no failover fires. Without such fresh samples the account is blocked, as before. Must be within 0..=100. |
| `[[probe]]`.name | string | **required** | Probe name. Unique. Referenced by `[[window]].probe`. |
| `[[probe]]`.kind | enum | **required** | `command` runs a program that prints usage JSON. `file` reads a JSON status file. `session_log` parses rate-limit events from session logs. `json-file` reads one window's usage from a JSON status file by pointers (D-56, below). There is no built-in OAuth or HTTP probe (D-04). |
| `[[probe]]`.command | [string] | `[]` | argv for kind `command`. Required when kind is `command`. |
| `[[probe]]`.path | string | `""` | File for kind `file`. Required when kind is `file`. |
| `[[probe]]`.account | string | unset | Account this probe describes. Must exist. |
| `[[probe]]`.every | duration | `"10m"` | How often the probe is read. |
| `[[probe]]`.window | enum | unset | kind `json-file` only. The window the sample is for: `five_hour`, `seven_day`, `rolling`, `weekly` or `monthly`. Required for `json-file`. Pacing reads `seven_day`. |
| `[[probe]]`.used_pointer | string | `""` | kind `json-file` only. JSON pointer (RFC 6901, starts with `/`) to the percent used, 0 to 100. Set this or `remaining_pointer`, not both. |
| `[[probe]]`.remaining_pointer | string | `""` | kind `json-file` only. JSON pointer to the percent remaining, 0 to 100. The sample's used percent is 100 minus this. |
| `[[probe]]`.resets_at_pointer | string | `""` | kind `json-file` only, optional. JSON pointer to the window's reset: epoch seconds (a number) or an RFC 3339 string with a zone offset (for example `2026-11-20T10:00:00Z`). A zone-less timestamp is refused. |
| `[[window]]`.account | string | **required** | Account the window belongs to. Must exist. |
| `[[window]]`.window | enum | **required** | `five_hour`, `seven_day`, `rolling`, `weekly` or `monthly`. |
| `[[window]]`.probe | string | `""` | Probe that feeds this window. Must exist when set. |
| `[[window]]`.brake_pct | f64 | unset | Brake for this window. Must be within 0..=100. For `five_hour` it takes precedence over the account's `brake_five_hour_pct`. Other windows use only this value. |
| `[[window]]`.limit_pct | f64 | unset | Limit for this window. Must be within 0..=100. Overrides `[defaults].limit_pct`. |
| `[[window]]`.stale_after_s | u64 | unset | Overrides `[defaults].stale_after_s` for this window. |
| `[[window]]`.on_stale | enum | unset | Overrides `[defaults].on_stale` for this window. Values: `assume_ok`, `assume_limited`, `use_last` (D-81). The zene instance sets `use_last` on both work windows (owner 2026-11-17). |
| `[[window]]`.dead_after_polls | u32 | unset | Overrides `[defaults].dead_after_polls` for this window (0 turns the dead-probe rule off for it). |
| `[reserve].enabled` | bool | `false` | **parsed only.** The reserve gate is not run. Reserve blocks can still be set by an operator (`kads account block --kind reserve`). |
| `[reserve].cutoff_pct` | f64 | `96.0` | **parsed only.** |
| `[reserve].horizon_h` | f64 | `24.0` | **parsed only.** |
| `[autoscale].enabled` | bool | `true` | When false, the fix factor is always 1.0 (gate `review_backlog`). |
| `[autoscale].backlog_slow` | u32 | `12` | Units awaiting review at which fix starts are halved. |
| `[autoscale].backlog_hold` | u32 | `24` | Units awaiting review at which no new fix starts (factor 0). |

**Validation**

- Probe names are unique. `kind` must be `command`, `file`, `session_log` or `json-file`.
- A `json-file` probe needs a non-empty `path`, an `account`, a `window` that is a window kind, and exactly one of `used_pointer` or `remaining_pointer`. Each pointer is empty or starts with `/`. The `window` and `*_pointer` keys are refused on other kinds.
- A `command` probe needs a non-empty `command`. A `file` probe needs a non-empty `path`.
- `every` must parse as a duration. A probe's `account` must exist.
- A window's `account` must exist. Its `probe` must exist when set.
- `brake_pct` and `limit_pct` must be within 0..=100.

**`json-file` probe (D-56)**

Reads one usage sample for one account and window from a JSON status file, for example the file a
watcher keeps current. `~/` at the start of `path` is `$HOME`. The used percent is `used_pointer`, or
100 minus `remaining_pointer`. The reset is `resets_at_pointer` when set. A missing file, a pointer
that resolves to nothing, a value that is not a number in 0 to 100, or a reset that is neither epoch
seconds nor an RFC 3339 string is a probe error, and no sample is stored: the probe never guesses a
value. The sample's `observed_at` is the file's modification time, so a file its writer stops
rewriting goes stale (`[defaults].stale_after_s`). A probe pass that reads an observation already stored
(same account, window and `observed_at`) stores and logs nothing (D-112), and a sample whose `resets_at` has
passed reads as unknown and never sets a limit. A sample alone blocks nothing: admission reads only
the samples of a `[[window]]` that names the probe. A weekly (`seven_day`) sample also feeds the
account's pace (`[[pace]]`, D-54), which reads the sample whether or not a window names the probe. The
zene instance has no codex probe and no `[[pace]]` table (owner 2026-11-17: no Luna pacing); the code and
its tests stay, and another instance may still configure them.

**Example**

```toml
[defaults]
stale_after_s = 900
on_stale = "assume_limited"
limit_pct = 100.0

[[probe]]
name = "work-usage"
kind = "file"
path = "/var/lib/kads/usage.work.json"
account = "work"
every = "10m"

[[window]]
account = "work"
window = "five_hour"
probe = "work-usage"
brake_pct = 40.0

[autoscale]
enabled = true
backlog_slow = 12
backlog_hold = 24
```

---

## pairings.toml

Duet limits, the lean tool sets, model profiles (`[profile.<name>]`) and lead/worker pairings
(`[pairing.<name>]`). A lane whose `runner` names a pairing runs a lead and a worker.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[limits].max_cycles` | u32 | `12` | Lead and worker rounds allowed on one unit before it is escalated. A pairing may override it with its own `max_cycles` (`kads-job/src/duet.rs:150`). |
| `[limits].max_packets_per_plan` | u32 | `6` | Work packets the lead may hand out in one plan. |
| `[limits].worker_max_requests` | u32 | `60` | Model requests a worker may make in one packet. |
| `[limits].lead_max_requests` | u32 | `60` | Model requests the lead may make in one plan. |
| `[limits].review_diff_chars` | u32 | `30000` | Characters of diff the lead sees when it reviews. The rest is summarised. |
| `[limits].handoff_chars` | u32 | `4000` | Characters of a handoff note carried from one packet to the next. |
| `[limits].json_retries` | u32 | `1` | Retries when a model returns malformed JSON before the packet fails. |
| `[lean_tools].worker` | [string] | `["Read","Edit","Write","Bash","Grep","Glob","WebSearch","WebFetch"]` | Tools a worker session may use. |
| `[lean_tools].lead` | [string] | `["Read","Grep","Glob"]` | Tools the lead may use. The lead plans and does not edit. |
| `[profile.<name>].model` | string | **required** | Model id (a `[[model]]`). Must exist. |
| `[profile.<name>].effort` | enum | unset | `low`, `medium`, `high`, `xhigh`, `max`. |
| `[profile.<name>].context_cap` | u64 | unset | Prompt cap, in tokens, for a session on this profile. |
| `[profile.<name>].autocompact` | u64 | unset | Autocompact threshold, in tokens. The example sets it equal to `context_cap`. |
| `[profile.<name>].max_requests` | u32 | unset | Cap on model requests per session. |
| `[profile.<name>].provider_route` | string | unset | Route used to reach the model. **parsed only.** |
| `[profile.<name>].lean` | bool | `true` | Whether sessions on this profile use the lean setup. **parsed only.** |
| `[pairing.<name>].lead` | string | **required** | Name of a `[profile.*]` for the lead (plans and reviews). Must exist. |
| `[pairing.<name>].worker` | string | **required** | Name of a `[profile.*]` for the worker (edits, builds, tests). Must exist. |
| `[pairing.<name>].why` | string | `""` | Free text. |
| `[pairing.<name>].max_cycles` | u32 | unset | Overrides `[limits].max_cycles` for this pairing. |
| `[pairing.<name>].strength` | f64 | unset | Strength of a lane running this pairing (D-106). Unset: the greater of the lead's and the worker's profile strength (the model at the profile's effort), since the stronger model plans or checks the work. |
| `[pairing.<name>].duet_prompts` | table | `{}` | Prompt files a duet of this pairing renders for its turns instead of the built-in text (D-65). Keys `plan`, `review`, `retry`, `final` (the lead) and `worker`, as for `[[agent]].duet_prompts`; each a path relative to the config directory, all optional. Used by every lane whose `runner.pairing` names this pairing. An agent whose runner names the pairing and sets its own `duet_prompts` uses that table instead, whole (not key by key). Set on the pairing only, not on `[profile.*]`: a profile is a model, used as lead in one pairing and as worker in others, so its turns would not be the same. |

**Validation**

- Every profile's `model` must be a `[[model]]`.
- Every pairing's `lead` and `worker` must be defined profiles.
- Every file in a pairing's `duet_prompts` must exist, and must render with every `duet` key set (checked by `kads config check`, as for agents, D-61).

**Example**

```toml
[limits]
max_cycles = 12

[profile.opus-medium]
model = "claude-opus-5-5"
effort = "medium"

[profile.haiku-max]
model = "claude-haiku-5-5"
effort = "max"
context_cap = 100000
autocompact = 100000

[pairing.opus-haiku]
lead = "opus-medium"
worker = "haiku-max"
```

---

## tiers.toml

Difficulty tiers (`[[tier]]`) and the escalation ladders per unit kind. A ladder may name `human`
and `defer` as terminal rungs without defining them.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[tier]]`.name | string | **required** | Tier name. Unique. Referenced by lanes and ladders. |
| `[[tier]]`.kind | enum | `feature` | Unit kind the tier applies to: `feature` or `bug` (or any other unit kind). |
| `[[tier]]`.below | f64 | unset | Difficulty ceiling for a feature rung, on a 0..1 scale. Must be above 0. Rungs are ordered by this value, ascending. The runtime that picks a tier from a score is not in this workspace yet, so this key is **parsed only**. |
| `[[tier]]`.model | string | unset | Model for a session at this tier. |
| `[[tier]]`.effort | enum | unset | Effort for a session at this tier. |
| `[[tier]]`.lanes | [string] | `[]` | Lanes this tier names. Each must be a `[[lane]]`. |
| `[ladder].feature` | [string] | `[]` | Escalation order for feature units: tier names, `human`, `defer`. Used by escalation (`kads-job/src/escalate.rs:33`). |
| `[ladder].bug` | [string] | `[]` | Escalation order for bug units (`escalate.rs:35`). |
| `[ladder].doctor` | [string] | `[]` | Escalation order for doctor units. **parsed only.** |

**Moving up (D-106, D-108).** When a lane cannot finish a unit (review rounds exhausted, a check
failing again, no commit with no retry left, the self-heal budget step), `escalate.rs` first
promotes by strength: if the holding lane has a strength, the unit's `min_strength` floor becomes
that strength, its rung round count restarts at 0, a `promote` decision is recorded (`kads task`
lists it), and only a lane strictly stronger may take it; `any_tier`, bands, band lending and
takeover do not bypass the floor (bands do not hold a promoted unit back at all: its floor picks
the lanes). The tier still steps up while a non-terminal rung is left. If no enabled lane is
stronger (a disabled lane does not count, D-139), the unit goes to the ladder's terminal rung
(`defer` for bugs, `human` for features) with the reason ("no enabled lane is stronger than F").
Only the next rung may take it (D-148): the enabled work lanes at the lowest strength above the
floor that take the unit's kind. A full or busy rung (max_open, memory) makes the unit wait
("waiting for solo-mid-sonnet (42), the next rung above 29 (failed on solo-low-vibe at 29)"); a
rung is passed over only when every lane in it is unavailable for a while (its account is
quota-blocked, after failover, or the lane is outside its `when`), and the wait text names the
rungs passed over. With every rung unavailable, the first stronger lane back takes it. A lane that
already holds the promoted unit keeps its rework. A unit already promoted whose
stronger lane is disabled later also waits, until the floor is cleared or a lane is enabled. A lane with no strength
steps the ladder as before. A move never goes down the ladder: a unit whose tier is not on it (a
port) stands on its original's rung, else the highest rung its history reached.

**Validation**

- Tier names are unique.
- Every ladder entry must be a defined tier, `human` or `defer`.
- Every tier's `lanes` entry must be a defined lane.
- `below` must be greater than 0.

**Example**

```toml
[[tier]]
name = "haiku-max"
kind = "feature"
below = 0.15
model = "claude-haiku-5-5"
effort = "max"

[[tier]]
name = "bug-easy"
kind = "bug"

[ladder]
feature = ["haiku-max", "sonnet-high", "opus-medium", "opus-xhigh", "human"]
bug = ["bug-easy", "bug", "bug-hard", "defer"]
```

---

## policy.toml

Global dispatch limits, budgets, review settings, named `[[policy]]` rules, CI and notifications.

The zene instance sets no `[[pace]]` table (owner 2026-11-17: no Luna pacing; reviewers run under the
`[global].max_reviews` cap only). The table below is the feature's reference, not the instance's config.

Levels (the Python `luna_pace.py` levels): 0 everything as the ceiling says; 1 scan starts paused; 2 fix ceiling halved; 3 no fix starts; 4 review ceiling capped at 1 (unless the review kind is unpaced). Level steps are written to kv `pace.<account>` by the `quota-probe` job, and the dispatch gate `pace` refuses a start that the level caps. A table whose account has no weekly sample stores nothing, so nothing is capped. The ceilings are the global `[global].max_concurrent` (fix, less the fix sessions on other accounts) and `[global].max_reviews` (review); there are no per-account ceilings. Only a lane whose own `account` is the paced account is paced (`kads why` shows `pace ...` when a gate refuses a start). Accounts reached only through an agent or a provider default are not paced.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[global].max_concurrent` | u32 | `5` | Fix sessions running at once across all lanes (gate `global_cap`). With `[admission] enabled` only a safety ceiling (`[admission].ceiling` replaces it when set). |
| `[global].max_reviews` | u32 | `3` | Review sessions running at once (gate `global_cap`). |
| `[global].reserved` | map<LaneKind,u32> | `{}` | Fix slots held back for a lane kind, for example `{ feature = 1 }`. Keys: `feature`, `bug`, `ci`, `integration`, `any`. A lane of the reserved kind may use them (gate `global_cap`). |
| `[global].max_rounds_bug` | u32 | `2` | Bug fix rounds per rung before a bug is moved up (`kads-job/src/run.rs`, `review_job.rs`). Per rung since D-106: a promotion or escalation starts the count at 0 (`Unit::rung_round`), so the count shown never exceeds this. |
| `[global].feature_max_rounds` | u32 | `2` | Feature fix rounds per rung before a feature is moved up (per rung, as above). |
| `[global].features_on` | bool | `true` | `false` stops all feature dispatch (gate `policy_hold`). |
| `[global].tick` | duration | `"15s"` | How often dispatch runs. Must parse as a duration. |
| `[global].provider_start_gap_s` | u64 | `0` | D-154. Seconds that must pass between two session starts on the same `[[provider]]` (gate `start_gap`): a lane whose runner model (solo, both sides of a pairing, an agent lane's agents) is on a provider that started a session less than this long ago waits. The last start counts starts planned earlier in the same tick, running and in-flight sessions, the `sessions` rows of the last hour (subagent rows left out) and each lane's `lanes_runtime.last_dispatch`, so a restart keeps it. 0: off (as before). At most 3600. `[[provider]].start_gap_s` overrides it. With `tick = "15s"` a 30 s gap lets a provider start a session every 30-45 s. |
| `[ranking].terms` | array of `{ term, order }` | absent: the D-15 order | Lexicographic order over ready fix units, applied within each selection class (own, unowned, queued); the class order itself is unchanged (D-48). Each entry: `term` is one of `ci`, `urgent`, `terra`, `pinned`, `priority`, `pct`, `tier_rank`, `escalation`, `rework`, `age`, `kind`, `round`, `clef` (D-89: `data.clef_rank`, Clef's urgency 0..1 from intake; unranked reads `[intake].default_rank`); `order` is `asc` or `desc` (default `asc`). Absent `[ranking]` gives `urgent desc, priority asc, pct asc, age asc`, the D-15 order, through the same code. Meaning: `ci`, `urgent`, `terra`, `pinned`, `rework` are booleans (`unit.ci`, `unit.urgent`, `unit.data.terra`, `unit.data.pinned`, status `rework` or `retry`; `terra` is also true for a unit that the enabled `[sweep_gate].item_filter` selects, D-81, so the Terra preference holds in advisory mode too); `priority` is `unit.priority`; `pct` is `unit.pct` with unset read as 0.5; `tier_rank` is the index of `unit.tier` in the `[ladder]` of tiers.toml for the unit's kind (`feature`; `bug`, `claim`, `test-fix`; `doctor`), unknown or unset last; `escalation` is `unit.escalation_level`; `age` is `unit.created_at`; `kind` is the index of `unit.kind` in `kind_order`; `round` is `unit.round`. Explanations show the deciding terms only when `[ranking]` is written or `--explain-rank` is passed. `kads rank` prints the full list. |
| `[ranking].kind_order` | [string] | `[]` | Unit kinds in preference order for the `kind` term. Each must be a unit kind. A kind not listed ranks after every listed one. |
| `[any_tier].tiers` | [string] | feature tiers + `bug`, `bug-hard`, `bug-easy`, `bug-urgent` | The tiers a lane with `any_tier = true` may take past its own `tiers` list (D-49). Each must be a `[[tier]]` when tiers.toml defines tiers. The table is top-level, not `[policy.any_tier]`, because `[[policy]]` is an array of tables. |
| `[sweep_gate].enabled` | bool | `false` | Turns the Terra sweep gate on (D-57, a port of `qwen/terra_priority.py`). Off, nothing is gated and no unit is refused. |
| `[sweep_gate].mode` | enum | `"enforce"` | `"enforce"` holds: dispatch is exclusive while the gate is open, and a train waits for Terra findings and sweeps. `"advisory"` (D-81, owner 2026-11-17) never refuses. Dispatch admits any unit, a train is not postponed, and a missing or wrong-commit required fix is a note. Required Terra fixes still go first in a train. `kads why` and `kads plan` show one line per lane that enforce would hold (`sweep_gate (advisory): Terra exclusive would hold this lane: ...`), and `kads why --train` and the train log record what enforce would have done. Any other value is refused. The zene instance sets `advisory`. |
| `[sweep_gate].activate_after_train` | integer | `26` | The gate applies to a fix base whose name ends `train-<N>` with N at or above this. A negative value is refused. |
| `[sweep_gate].kinds` | [string] | `["buttons", "session"]` | Sweep kinds that must each complete for the current base before the next train. Letters, digits, `-` and `_`; listed once. |
| `[sweep_gate].item_filter` | expression | `"unit.terra"` | Selects the Terra findings: a unit matching it is a Terra finding. Required when enabled; each name must have a known root. The instance uses `unit.cluster starts_with "gui-" or unit.angle == "gui-sweep"`, the Python `is_terra` rule (see `starts_with` under **Condition expressions**). |
| `[sweep_gate].exclusive_exempt` | expression | `""` | Units allowed to start while the gate is exclusive. Evaluated with `lane.*` and `unit.*`. Empty: none. A lane takes an exempt unit only when no Terra unit is available to it. |
| `[sweep_gate].summary` | path template | `""` | SUMMARY file each sweep writes, with `{train}` (the base's last segment) and `{kind}`. When set, a `complete` sweep needs its summary, and a `failed` sweep counts as done only with a summary written after it started. With no record for a kind, a SUMMARY on disk satisfies it and a missing one makes it wait (the Python marker-less case). A `running` or `error` record waits. Empty: summaries are not checked, and a kind with no record waits. |
| `[sweep_gate].note` | string | `""` | Why the gate is in force. Shown with the gate's reasons in `kads why`. |
| `[sweep_gate].stale_after` | duration | `"6h"` | D-91. A `running` sweep record older than this, with no sweep running in the supervisor, is stale (the supervisor died mid-sweep): the `sweep` job records it `error` and runs the kind again. |
| `[sweep_gate].preflight` | argv template | `[]` | D-91. Run before each sweep with the `commands` placeholders; a non-zero exit skips the sweep (no record is written, so the next job run tries again) and its output is the job's line. Use it to check what the sweep needs, e.g. that the pinned build is this train's. Empty: no check. |
| `[sweep_gate].findings` | [path template] | `[]` | D-91. JSONL files the sweep scripts write findings to (`{base}`, `{train}`, `{kind}` filled in). After a sweep finishes (`complete` or `failed`), each row whose `report_evidence` names a file in the sweep's run folder (the directory of `summary`) enters through intake as a bug unit: id = its `cluster`, `data.terra = true`, `data.sweep = {base, train, kind}`, source key `sweep:<cluster>`. Re-reading is harmless (`known`). A line that is not a JSON object is reported once as an event. |
| `[queue].mode` | enum | `"split"` | D-88. `"split"`: lanes are split by `kind`, `max_pct`, `urgent_only` and `[global].reserved` apply, `features_on = false` refuses feature lanes and a block policy scoped by `kinds` refuses lanes of that kind (the behaviour before D-88). `"single"`: one ordered queue. Every lane takes the best-ranked unit it can do whatever its kind; lane `kind`, `max_pct`, `urgent_only` and `reserved` are not read; `features_on = false` and a `kinds` block policy hold the matching units instead of lanes; a unit with no tier is taken by any lane; `tiers` (with `any_tier`) and a model's `slots_by_kind` stay as the capability filters. |
| `[bands].default` | band name | middle band | D-95. The band of a unit with no kind or tier match and no `pct`. |
| `[bands].lend` | bool | `true` | D-95. A band with nothing it can start (no ready unit its lanes may take, or none of its lanes can start for a real reason: account at its limit, lane or model resting, schedule block, RAM) lends its unused share to the first band in its lend order that can start something. Capacity moves, not work. Running sessions are never stopped; a band's share returns as sessions finish. |
| `[bands].takeover_after` | duration | `""` (never) | D-95. A lane of a harder band may take an easier band's unit once that band has had work, none of its enabled lanes can start, it runs nothing, and none of its lanes has started a session for this long (read from `lanes_runtime`; a lane that never started anything is not counted as waiting). Never downward to harder work. |
| `[[band]].name` | string | required | D-95. Tables are written easiest first. With none written there are no bands. |
| `[[band]].below` | f64 | required except on the last | D-95. A unit whose difficulty `pct` (0 = easiest) is below this falls here, unless a `kinds` or `tiers` entry claimed it. Must rise from band to band; the last band takes the rest. |
| `[[band]].tiers` | [string] | `[]` | D-95. Unit tiers that put a unit here whatever its `pct` (a tier is the stronger signal). |
| `[[band]].kinds` | [string] | `[]` | D-95. A unit kind (`port`) or `ci` (a CI regression) that puts a unit here. Checked first; a unit marked `ci` goes to the band naming `ci` before any band naming its kind, so a CI fix's port (kind `port`, `ci` set) is with the CI work (D-151). |
| `[[band]].share` | u32 | `1` | D-95. Fix sessions the band runs at once when every band has work. The global cap `[global].max_concurrent` still bounds the total. With `[admission] enabled` it is the band's weight in the deficit order instead (D-136). |
| `[[band]].lend_to` | [string] | nearest first | D-95. Bands this one lends its spare share to, in order. Default: the nearest band first, a tie going to the harder band (bottom: medium, top; medium: top, bottom; top: medium, bottom). |
| `[intake].enabled` | bool | `true` | D-89. Every incoming item (a `kads submit` work unit, `kads unit add`, a scan's finding, a sweep finding, a CI failure, a unit `import-new` adds) passes intake: `known` (same id or source key: nothing written), `duplicate` (kept as a dropped unit, `merged_into` the original, the original's `data.duplicates` lists it), `rejected` (kept dropped with the reason) or `queued` (ranked). Each decision is `data.intake` on the unit and an event with actor `intake`. Off: items are queued and recorded with `by = "off"`. |
| `[intake].clef_provider` | provider name | `""` | D-89. A providers.toml provider with `adapter = "clef"`. Empty: the rule decides and every queued item is flagged `data.intake.clef_pending`. |
| `[intake].clef_model` | string | `"clef-flash"` | D-89. The Clef model asked. |
| `[intake].clef_timeout_s` | integer | `30` | D-89. Socket timeout of one Clef request (one attempt per question). At least 1. |
| `[intake].clef_calls_per_pass` | integer | `40` | D-89. Clef requests one intake pass may make. The first Clef failure in a pass also stops further requests in it, so a dead server costs one timeout. |
| `[intake].same_threshold` | f64 | `0.85` | D-89. Clef's `same` probability at or above which two items are one defect (PY `patrol/dedup.py`). When Clef answered for every candidate and said "different", the rule is not applied. |
| `[intake].max_candidates` | integer | `5` | D-89. Existing units compared with one item, closest first (same file and line window, same title, then title overlap). |
| `[intake].line_window` | integer | `10` | D-89. The rule's "same place": same file (one path a suffix of the other on a `/`) and lines at most this far apart, or a line unknown; plus the same normalised title. |
| `[intake].default_rank` | f64 | `0.5` | D-89. What the `clef` rank term reads for a unit Clef has not ranked, so the existing queue keeps its order. |
| `[intake].pass_batch` | integer | `20` | D-89. Units the `clef-pass` job ranks per run (flagged units first, oldest first). |
| `[intake].backfill` | bool | `false` | D-89, stream/rest. The `clef-pass` job also runs the re-rank sweep: every open unit (any status that is not final, accepted or integrating; not a port, not running now) that Clef has not ranked on its current scale (`data.clef.scale`) is ranked, `rerank_batch` per run, ready units first, then urgent, then higher `priority`, then oldest. The sweep is also on, whatever this key says, in `[queue] mode = "single"` (one queue ranks bugs against features, so all of it must be on one scale) and while a `kads queue rerank` request is recorded (kv `clef.rerank`). A ranked unit is compared with the other ranked open units in the same file with a similar title (Clef's `same` at `same_threshold`); a duplicate is linked the way intake links one (dropped with `merged_into` and the reason, listed in the original's `duplicates`, an event), and only when it is idle; otherwise it gets `data.possible_duplicate_of`. Progress (`kv clef.rerank.progress`) is what `kads status` shows as `Clef ranked X of Y`. Clef down: the run stops at the first failure and the sweep waits for the next run. Dispatch is never held: the sweep only writes rank fields on a fresh read of each unit. |
| `[intake].rerank_batch` | integer | `200` | Units the re-rank sweep ranks per `clef-pass` run (one Clef request each, plus at most `max_candidates` `same` requests for a unit that has a near twin). |
| `[intake].pass_max_s` | integer | `300` | Wall-clock bound of one `clef-pass` run, in seconds; the sweep goes on at the next run. The supervisor waits only 2 s for a `clef-pass` run (other jobs: 180 s), then leaves it on its own thread, so ranking never holds dispatch; the run is reported when it ends. Measured 2026-11-18: about 1.0 s per rank request on the local clef-flash, so the default 200 units fit in one run. |
| `[intake].context` | string | `"A software project. One work item follows."` | D-89. One sentence about the product, sent to Clef with every item. |
| `[patrol].enabled` | bool | `false` | D-90. The `patrol` job submits one scan per run when on; off, the job says so and does nothing. |
| `[patrol].kind` | string | `"patrol"` | D-90. The submit kind of a scan; pipeline.toml needs a manual trigger for it (validated when enabled). The scan's role and agent come from that step (any model or harness in roles.toml / agents.toml). |
| `[patrol].areas` | [path] | `[]` | D-90. Directories (relative, inside the repository) the patrol chooses from. Empty: every directory directly under `area_root` at the fix base. |
| `[patrol].area_root` | path | `"src"` | D-90. Where areas are listed from when `areas` is empty. |
| `[patrol].runs_per_day` | integer | `4` | D-90. Scans submitted per UTC day at most. |
| `[patrol].max_findings_per_run` | integer | `10` | D-90. Findings intake admits from one patrol scan; the rest are kept dropped with the reason `over [patrol].max_findings_per_run`. |
| `[patrol].max_open_findings` | integer | `20` | D-90. While this many patrol findings are queued, in rework or being fixed (not yet reviewed), the job submits nothing. |
| `[patrol].angles` | [string] | `[]` | D-90. Angles used in turn (`unit.data.angle`). |
| `[patrol].max_files` | integer | `40` | D-90. Files of the area listed for the finder (`unit.data.files`), most recently changed first. |
| `[patrol].off_peak` | `{ days, from, to, tz }` | absent | D-90. The job submits only inside this window (`days` default `mon-sun`, `tz` default `local`). Absent: any time. The scan's own model blocks (`[[model.block]]`) still apply at dispatch. |
| `[[pace]].account` | account name | required | The account to pace (D-54). Must be defined in accounts.toml, once per table. Its weekly (`seven_day`) usage sets the level. |
| `[[pace]].enabled` | bool | `true` | Off switch for this table. A disabled table paces nothing. |
| `[[pace]].reserve_pct` | f64 | `5.0` | Percent held back as a reserve. Weekly used at or above `100 - reserve_pct` forces level 4. Must be in 0..100. |
| `[[pace]].burn_window` | duration | `"2h"` | Look-back for the burn rate: the rise of weekly used over this window, measured after the last weekly reset, and only when an hour of samples lies after that reset. |
| `[[pace]].up` | f64 | `1.2` | The level goes up one step when burn exceeds budget times this. Must be above 0. |
| `[[pace]].down` | f64 | `0.7` | The level goes down one step when burn is below budget times this. Must be at least 0. |
| `[[pace]].up_every` | duration | `"30m"` | Minimum time between two up steps. |
| `[[pace]].down_every` | duration | `"60m"` | Minimum time between two down steps. |
| `[[pace]].stale` | duration | `"1h"` | A pace or weekly sample older than this is ignored, so the ceilings apply again. |
| `[[pace]].unpaced` | [string] | `[]` | Kinds that are never paced: `fix`, `review`, `scan`. An unpaced review keeps its ceiling with no qa cap (the Python LUNA-QA-UNPACED). |
| `[[pace]].fix_only_when_others_out` | bool | `false` | Fix ceiling is 0 while any account in `others` is available (admitted and not rested). Warns when `others` is empty. |
| `[[pace]].others` | [string] | `[]` | Accounts whose availability counts for `fix_only_when_others_out`. Each must be defined and not the paced account. |
| `[budgets].enabled` | bool | `true` | Enforce the limits below. |
| `[budgets].max_new_sessions` | u32 | `8` | New sessions started per dispatch cycle (`kads-job/src/ledger.rs:203`). |
| `[budgets].implementation_attempts_per_checkpoint` | u32 | `2` | Implementation attempts before a checkpoint goes to a person (`ledger.rs:221`). |
| `[budgets].max_diagnostics` | u32 | `2` | Diagnostic sessions per run (`ledger.rs:222`). |
| `[budgets].max_integration_sessions` | u32 | `2` | Integration sessions per run (`ledger.rs:212`). |
| `[budgets].max_auto_revives` | u32 | `2` | Automatic revives of a stuck unit before it is parked (`kads-train/src/autopilot.rs:99`). |
| `[budgets].diagnostic_retry_after_h` | f64 | `6.0` | Hours before a diagnostic can be retried (`autopilot.rs:144`). |
| `[review].two_stage_features` | bool | `true` | Feature units get a second review stage (`feature-verify`) after the code review. When `false`, a feature's code-stage accept is final (`kads-job/src/review.rs`, `decide`). |
| `[review].evidence_regex` | string (regex) | `(?i)([\w./+-]+\.[A-Za-z0-9]+:\d+\|\b(exit\|rc\|ctest)\b\D{0,12}\d+)` | A review must cite evidence that matches this: `file:line`, or `exit`, `rc` or `ctest` followed by a number. Must compile. |
| `[review].platform_note` | string | `""` | Platform note added to reviews. **parsed only.** |
| `[review.small_fix].enabled` | bool | `true` | Allow a reviewer to commit a small fix itself, verified afterwards, and accept it as ACCEPT-FIXED (`kads-job/src/review_job.rs:186`). |
| `[review.small_fix].product_lines` | u32 | `40` | Most product code lines a small fix may change. |
| `[review.small_fix].product_files` | u32 | `3` | Most product files a small fix may change. |
| `[review.small_fix].test_lines` | u32 | `120` | Most test lines a small fix may change. |
| `[review.small_fix].test_files` | u32 | `4` | Most test files a small fix may change. |
| `[review.small_fix].commits` | u32 | `2` | Most commits a small fix may contain. |
| `[review.diversity].enabled` | bool | `false` | **No effect since D-107.** A reviewer is now always of another family than every model that ran a fix session on the unit's branch (lead and worker, every round), with no fallback: with no independent review lane the unit waits in QA ("waiting for an independent reviewer (fixed by: ...)" in `kads why --unit` and `kads task`). Kept so existing files load. |
| `[review.diversity].mode` | enum | `"require"` | **No effect since D-107** (as if always `require`). |
| `[review.diversity].max_wait_h` | f64 | `6.0` | **No effect since D-107.** |
| `[[policy]]`.name | string | **required** | Policy name. Unique. Used in `kads policy`, in `kads why`, and in `policy.<name>` expressions. |
| `[[policy]]`.enabled | bool | `true` | `false` takes the policy out of force. |
| `[[policy]]`.effect | enum | `"block"` | `block`: matching lanes take no work while the policy is in force. `prefer`: non-exempt lanes take only units that match `unit_filter` while it is in force (D-14). |
| `[[policy]]`.when | expression | `"true"` | When the policy is in force. Evaluated with no lane and no unit. |
| `[[policy]]`.blocks | scope | empty | Lanes the policy applies to. See **Scope** below. Empty matches every lane. |
| `[[policy]]`.exempt | scope | empty | Lanes the policy does not apply to. See **Scope** below. Empty exempts none. |
| `[[policy]]`.unit_filter | expression | `""` | For `prefer` policies: the units that stay eligible. Evaluated with the lane and the unit. Empty matches every unit. |
| `[[policy]]`.note | string | `""` | Free text. Shown in `kads why` and `kads policy explain`. |
| `[[policy]]`.owner | string | `""` | Who owns the policy. Returned as evidence when the policy refuses a lane (gate `policy_hold`, `engine.rs`). |
| `[[policy]]`.expires | date `YYYY-MM-DD` | unset | The policy is out of force after this date. A date that has passed produces a warning. |
| `[ci].enabled` | bool | `false` | Master switch for hosted CI (D-62, `kads-train/src/ci.rs`). False runs no CI command of any kind: no submit, no watch, no repair record. Zene's instance is on (owner 2026-11-17: CI back on, `ci/*` pushes only). |
| `[ci].push_policy` | string | `""` | Named `[[policy]]` that must be active for the submit step, the only step that pushes. Empty, or a name no active policy matches, blocks submit. Required when `enabled` is true (`kads-cli/src/doctor.rs`). |
| `[ci].watch_policy` | string | `""` | Named `[[policy]]` that must be active for the watch step, which only reads (`runs_command`, `failed_log_command`, `run_log_command`). Watching works without pushing (`watch_allowed`, `kads-train/src/ci.rs`). |
| `[ci].command` | [string] | `[]` | Submit argv, the push. Placeholders `{train}`, `{train_short}`, `{sha}`, `{sha12}`, `{remote_ref}`. It runs in the CI checkout at the train's sha, with `KADS_CI_BRANCH` and `KADS_CI_SHA` set and no shell. It is not run under `no_push_env`, because pushing is its purpose. Example: `["git", "push", "product", "HEAD:refs/heads/{remote_ref}"]`. Never runs when the secret scan does not pass. |
| `[ci].secret_scan` | [string] | `[]` | Argv run in the CI checkout before any push, with `{base}` (the merge-base of sha and `public_ref`) and the other placeholders. Exit 0 is clean. Non-zero, a spawn error or an empty argv is `scan-failed`, and nothing is pushed (fail closed). |
| `[ci].runs_command` | [string] | `[]` | argv that prints the workflow runs of the candidate as JSON on stdout. Placeholders `{sha}`, `{sha12}`, `{train}`, `{train_short}`, `{remote_ref}`. The shape is in **Hosted CI command contracts** below. |
| `[ci].failed_log_command` | [string] | `[]` | argv that prints the failed-job log of one run. Placeholder `{run_id}`. Each failed run is classified once from its log: infrastructure notifies and queues nothing; needs-reproduction queues one urgent CI bug per signature. |
| `[ci].run_log_command` | [string] | `[]` | argv that prints the whole log of one run (`{run_id}`). The green verdict is read from it (ctest totals). Empty means green is always `unverified-green`. |
| `[ci].infra_markers` | [string] | `[]` | Substrings, matched case-insensitively against a failed log. A match is infrastructure. Empty means every failure needs a reproduction. Zene's instance uses the list from `qwen/train_ci.py` `failure_kind`. |
| `[ci].ref_template` | string | `"ci/{train_short}-{sha12}"` | Branch name a submission pushes to, rendered into `{remote_ref}`. Placeholders `{train_short}`, `{sha12}`, `{train}`, `{sha}`. |
| `[ci].worktree` | string | `""` | Checkout the candidate is pushed from. Created with `git worktree add --detach` when missing. An existing one must be clean and is moved to the sha. Empty refuses submit. |
| `[ci].public_ref` | string | `"refs/remotes/product/main"` | Public base. The scan covers `merge-base(sha, public_ref)..HEAD`. KADS does not fetch it. Whoever keeps that ref current does so outside KADS. |
| `[ci].branch_prefix` | string | `"ci/"` | Only runs whose `head_branch` starts with this prefix count as the candidate's runs. |
| `[ci].required_runs` | [string] | `[]` | Workflow names that must exist and succeed for a green verdict. A missing one is `waiting-for-actions`. Empty means every run must succeed. |
| `[ci].trigger_pattern` | string | `""` | Pattern that starts CI. **parsed only.** |
| `[ci].push_on` | [string] | `["promoted"]` | Which pushes `command` makes. `"promoted"`: the promoted fix base, once per sha (`submit`). `"candidate"`: each train candidate, pushed by the train after its merges and pending repairs and before its bar, once per candidate sha, and the train does not wait for it (`submit_candidate`, D-82). Any other word fails config check. The candidate's record has `candidate: true`; its runs are watched while it is the last record, fix base or not. |
| `[ci].triage_step` | string | `""` | Pipeline step a new CI failure unit enters, so a reviewer classifies it (`product`, `infrastructure`, `duplicate`) before a fix lane takes it (stream/train, `ci_watch::poll_cfg`). A triage verdict of `infrastructure` reruns the run (below). Empty: the unit is a classic queued unit, as before. Must name a step. |
| `[ci].fix_tier` | string | `""` | Tier of a CI failure unit, so a lane can take CI failures alone (zene: `ci-urgent`, lane `ci-deepseek`). Must be a defined tier. |
| `[ci].rerun_command` | [string] | `[]` | argv that reruns the failed jobs of run `{run_id}` (zene: `gh run rerun {run_id} --failed --repo ...`). Used for a failure the markers or the triage call infrastructure. A GitHub request, not a push (`push` in it is refused). Empty: an infrastructure failure only notifies. |
| `[ci].max_reruns` | u32 | `2` | Reruns per candidate sha (kv `ci.reruns.<sha>`). Past it, or when the rerun request fails, a person is notified. |
| `[ci].handoff_sol` | bool | `false` | A product CI failure is also handed to the supervise step (`[train.handoff]`, Sol) once per (sha, run name), with the log excerpt and a repair checkout at the sha. |
| `[ci].submit_after_fixes` | bool | `false` | Fixes first (D-152, `kads-train/src/ci_gate.rs`). True: a submit, promoted and candidate alike, is skipped while a CI failure unit filed from an earlier CI record (`data.ci_source_sha` another sha) is still open, so a new hosted run (and the CI units and Sol handoffs it files) waits until the previous round's fixes are in. A unit is resolved when its fix is in the base being pushed (`integrated`; for a candidate also a unit that train merged), when it ended without a fix (`dropped`, `driver-error`, `no-result`), when only a person can move it (`blocked-diagnostic`, `parked`, `held`, `human-queue`, `frontier-exhausted`, import-only `escalated`, `integration-request`, `build-failed`), or when it is `port-pending` and its port unit is resolved. Everything else is open (queued, fixing, in review, `accepted` not yet merged, `blocked-build`, `budget-exhausted`, `deferred`, ...). A skip is the job line `submit: skipped: waiting for N CI fix(es) from <sha12> to merge: <unit (status)>, ...` (a skip, not a failure: `kads health` stays green) and, in the train's notes, `hosted CI candidate: skipped: ...`; nothing is recorded in kv `ci.status`, so the next poll tries again. The train never waits for it. `kads why --train` adds a `ci fixes first:` line. False: as before. |
| `[ci].submit_after_fixes_max_wait` | duration | `"24h"` | An open CI failure unit filed (`created_at`) longer ago than this no longer holds a submit back, so a unit stuck in an automatic state cannot stop CI for good. A submit that goes ahead past such units appends a `train` event `hosted CI <promoted\|candidate> submit of <sha12> proceeds past [ci] submit_after_fixes_max_wait (...)` naming them. Must parse and be above zero (checked even while `submit_after_fixes` is false). |
| `[ci].submit_after_fixes_mode` | `"all"` \| `"any"` | `"all"` | D-153. `all`: as `submit_after_fixes` above, every open CI fix of every earlier record holds the submit. `any`: only the latest round is read. L is the `ci_source_sha` of the newest CI failure unit (by `created_at`) from another sha than the one pushed; the submit is clear once one of L's units is fixed in (`integrated`; for a candidate, merged by that train; `port-pending` judged through its port by the same test), or when none of L's units is open any more. A unit that ended without a fix or waits on a person is not progress, but it is not waited for either. Older rounds' units are not read. Skip line: `submit: skipped: waiting for 1 of N CI fix(es) from <sha12> to merge: <open units> ([ci] submit_after_fixes, mode any; ...)`, N being the number of units L filed. `submit_after_fixes_max_wait` applies to L's open units as in `all`. Any other word fails config check. |
| `[ci].remote` | string | `""` | The git remote a push must go to. Set: a `git push` must name it (any other argv must contain it). Empty: the remote is only checked not to be `origin` and not to be a URL. `origin` is refused in every case. Zene's instance sets `product`. |
| `[ci]` push guard | rule | (D-82) | A push is refused unless its destination is `ci/...` (short or `refs/heads/ci/...`) or `refs/tags/v...-test...` (no `/` in the tag name), and never `main` or `master`. The argv may not contain `--force*`, `--mirror`, `--delete`, `--prune`, `--receive-pack`, `--exec`, `--repo`, a short-option cluster with `f` or `d`, a `+` or `:` refspec, or `origin`; every refspec destination must be allowed and one must be the reference. A `git push` is recognised by program `git` and first argument `push`. Refusal is status `refused`, with an event and a notice, before the scan or any command runs. `kads config check` applies the same rules to `ref_template` and `command` with sample values (`kads-core config/policy.rs` `ci_push_refusal`, `ci_argv_refusal`). |

### `[sessions]` (D-115, D-116)

How the supervisor runs a session. In unit mode each session is a transient systemd user unit, so a
supervisor restart, update or crash neither drains nor loses the sessions that are running.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[sessions].mode` | `"unit"` \| `"thread"` | `"unit"` | `unit`: each dispatch writes `<state>/sessions/<id>/launch.json` and runs `systemd-run --user --unit=<unit_prefix><id> --slice=<slice> --collect -p Type=exec [-p MemoryHigh= -p MemoryMax=] -- kads --home <home> session-run <id>` with the supervisor's environment (systemd's per-service variables left out) and working directory; output goes to `session-run.log` beside the spec. `kads session-run` does what the session thread did, records the unit cgroup's `memory.peak` on its `sessions` rows (`memory_peak`, bytes) and writes `outcome.json` atomically. The supervisor reads all its units' states with one `systemctl --user show` per cycle; an ended unit is collected (`collected` written), and one with no outcome (killed, out of memory) is a lost session: its claims are released and an event names the unit. On start the supervisor adopts units still active and collects the ones that ended meanwhile. `kads stop` and SIGTERM leave units running; `kads stop --drain` and `kads run --once` wait for them. Units run only when the supervisor is the process a systemd service started (`SYSTEMD_EXEC_PID` equals its pid; systemd 248+): a `kads run` in a terminal or a test runs threads and says so once (`INVOCATION_ID` alone is inherited by every process under a terminal scope, so it is not used). A unit that cannot be started runs as a thread, with an event. `thread`: sessions are supervisor threads (the rollback). The environment variable `KADS_SESSIONS_MODE=unit\|thread` overrides both. |
| `[sessions].slice` | string | `"kads-sessions.slice"` | Slice the session units go in. |
| `[sessions].unit_prefix` | string | `"kads-s-"` | Unit name prefix. |
| `[sessions].memory_max_gb` | number | `0` | `MemoryMax` of a session whose sandbox profiles set no `limits.mem_gb`. 0: no limit. |
| `[sessions].memory_high_fraction` | number | `0.85` | `MemoryHigh` as a fraction of the unit's `MemoryMax` (0 < f <= 1). |
| `[sessions].systemd_run`, `.systemctl` | string | `"systemd-run"`, `"systemctl"` | Programs used (tests point them at stubs). Without `DBUS_SESSION_BUS_ADDRESS` / `XDG_RUNTIME_DIR` in its environment the supervisor gives them `/run/user/<uid>` and its `bus`. |

`sandboxes.toml` `limits.mem_gb` is enforced through the unit (D-116): `MemoryMax` is the largest
`mem_gb` of the sandbox profiles of the models the session runs (both sides of a duet), else
`memory_max_gb`. `cpu_s`, `procs` and `disk_gb` are still not enforced (only `wall`).

### `[telegram]` (D-181)

The owner talks to KADS over a Telegram bot: `kads telegram serve` (user unit `kads-telegram.service` on the zene
instance) long-polls `getUpdates`. A text message from an allowed user becomes a unit of `submit_kind`, with
`data.target` = the message and `data.snapshot` = `kads status`, `health` and `agents` output at submit time; when the
unit is final, the `reply` (else `summary`) of its latest run's `output.json` goes back to the chat as a reply. `/status`
answers at once (panel headline and health verdict); `/help` lists the commands. Anyone not in
`TELEGRAM_ALLOWED_USERS` is ignored (one `operator` event per unknown sender per process). The token and message
texts reach `curl` on stdin, never in argv. State: kv `telegram.offset` and `telegram.open`. Code:
`crates/kads-cli/src/telegram.rs`. The zene instance routes `owner-chat` to role `owner-chat` (kind review, read-only),
whose agents fail over by quota (D-177): Opus medium on personal, Opus medium on work, Terra high, DeepSeek V4.1 Flash on
Mistral Vibe.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `[telegram].enabled` | bool | `false` | `serve` and `once` refuse (and retry) while false. |
| `[telegram].env_file` | string | `~/.config/kads/secrets/telegram.env` | `KEY=value` file with `TELEGRAM_BOT_TOKEN` and `TELEGRAM_ALLOWED_USERS` (comma-separated numeric user ids; empty is refused). A leading `~/` is the home directory. Keep it mode 600. Required non-empty when enabled. |
| `[telegram].submit_kind` | string | `owner-chat` | The `kads submit` kind a message becomes. When enabled, pipeline.toml must have a manual trigger for it. |
| `[telegram].poll_timeout_s` | u64 | `50` | Seconds one `getUpdates` long poll waits, 1..=100. |
| `[telegram].reply_timeout` | duration | `30m` | After this long with the unit not final, the chat is told its status and the bot stops waiting for it. |
| `[telegram].max_open` | u32 | `3` | Messages waiting for an answer at once; a further message gets a "busy" reply. At least 1. |

### `[admission]` (WP-A, D-135..D-137)

Memory-budget admission: replaces the fixed session count with what the box can hold. Off by
default; with the table absent or `enabled = false`, dispatch is unchanged (the fixed caps, the
`ram_floor` / `disk_floor` gates and `band_capacity` shares).

With `enabled = true` a session starts only when (gates `account_cap`, `outside_ceiling`,
`band_floor`, `memory_pressure`, `memory_budget`, `disk_budget`):

- `Σ reserve(running) + Σ reserve(planned this tick) + reserve(new) <= budget`, with
  `budget = min(slice MemoryHigh − build_pool_gb − train_gb (while a train runs), MemAvailable − ram floor + resident)`.
  `resident` is what the running sessions already hold of their reserves (the slice's anonymous
  memory, `memory.stat` `anon`, at most their summed reserves; page cache is left out because
  `MemAvailable` already counts it as available): `MemAvailable` already excludes it, so it is
  added back once instead of being counted twice. Unreadable slice use counts as 0 (stricter). The
  slice is `[sessions].slice`; its `MemoryHigh` (else `MemoryMax`) and `memory.stat` `anon` are read from
  its cgroup under the user manager (`kads-sessions.slice` is `.../user@<uid>.service/kads.slice/kads-sessions.slice`),
  or, before the slice exists, `MemoryHigh` from `systemctl --user show`. An unlimited or unreadable
  slice leaves the host bound alone. A train runs while the store's `train.lock` is held by a live
  process (read-only views) or the supervisor runs one.
- `/proc/pressure/memory` `some avg60` is below `psi_some_avg60_pct` (unreadable: not checked).
- `free disk − Σ disk reserve(running + planned) − disk reserve(new) >= disk floor`.
- the account runs fewer than `account_caps.<account>` sessions (any role); a band-exempt fix lane's
  kind runs fewer than `outside_ceiling`; and a fix start leaves room for the floors not yet met
  (`band_floor`, `review_floor`, below).

`reserve(lane)`: with `learn`, the `percentile` (nearest rank) of the lane's `sessions.memory_peak`
values from the last `learn_days` days once there are `min_samples`; else of every session of its
driver model in the same role; else `fix_gb` (fix) or `review_gb` (review) plus `subagent_gb` per
`[[lane.subagent]]`. Subagent rows (purpose `subagent:*`) carry no peak and are not read; a learned
peak already holds the subagents (they run in the session's unit). A running session whose lane was
removed is reserved by its recorded model and role.

`[global].max_concurrent` (or `ceiling` when set) is then only a safety ceiling on fix sessions.

Fairness (D-136): lanes are evaluated band-exempt fix lanes (CI fixes, ports: outside the bands)
first, then banded fix lanes by band deficit (a band under `band_floor` first, then the fewest
running per unit of `[[band]].share`, re-judged after every start), other fix lanes, other lanes, and
`overflow` lanes last. `band_capacity` never refuses; instead a fix lane whose band is at or above
its floor must leave room (memory headroom after its own reserve) for one session of every other
band that has startable work and runs below its floor, at the largest reserve of that band's
startable lanes, and for `review_floor` reviews while a review lane could start. Weights act through
the order: freed room goes to the band furthest below its share.

`kads slots` prints the budget's arithmetic, the reserves running and planned, the headroom (and how
many default fix / review sessions it holds), PSI, disk, the ceiling, the account caps and each
enabled lane's reserve with its source. `kads why` prints the first three of those lines.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[admission].enabled` | bool | `false` | Admit by the budget above. |
| `[admission].ceiling` | u32 | `0` | Safety ceiling on fix sessions while on; 0: `[global].max_concurrent`. |
| `[admission].ram_floor_gb` | number | unset | RAM `MemAvailable` keeps. Unset: repo.toml `[resources].ram_floor_gb`. |
| `[admission].ram_floor_gaming_gb` | number | unset | The same while gaming. Unset: `[resources].ram_floor_gaming_gb`. |
| `[admission].disk_floor_gb` | number | unset | Disk kept free. Unset: `[resources].disk_floor_gb`. |
| `[admission].fix_gb` | number | `1.5` | Default reserve of a fix session (> 0). |
| `[admission].review_gb` | number | `0.7` | Default reserve of a review session (> 0). |
| `[admission].subagent_gb` | number | `0.5` | Added to a default reserve per `[[lane.subagent]]`. |
| `[admission].learn` | bool | `true` | Learn reserves from `sessions.memory_peak`. |
| `[admission].percentile` | number | `95` | Percentile of the peaks, in (0, 100]. |
| `[admission].min_samples` | u32 | `3` | Peaks needed before a learned reserve is used (>= 1). |
| `[admission].learn_days` | u32 | `14` | Peaks older than this are not read (>= 1; the world loads at most 60 days). |
| `[admission].build_pool_gb` | number | `9.0` | Held back in the slice for the machine build pool (zene-jobserver: 2 builds x 6 jobs). |
| `[admission].train_gb` | number | `6.0` | Held back while a merge train runs. |
| `[admission].slice_high_gb` | number | `0` | The slice's `MemoryHigh` in GB; 0 reads it from the cgroup or systemd. |
| `[admission].psi_some_avg60_pct` | number | `5.0` | Refuse while memory PSI `some avg60` is at or above this; 0: off. |
| `[admission].disk_fix_gb` | number | `3.0` | Disk reserve of a fix session (a lane's `needs.disk_gb` above 0 wins). |
| `[admission].disk_review_gb` | number | `1.0` | Disk reserve of a review session. |
| `[admission].account_caps` | map<account,u32> | `{}` | Sessions at once per account, any role, e.g. `{ personal = 4, work = 3 }`. Each name must be an `[[account]]`. Unlisted: no cap. |
| `[admission].band_floor` | u32 | `1` | Slots each band with startable work keeps (0: none). |
| `[admission].review_floor` | u32 | `1` | Reviews kept room for while a review lane could start (0: none). |
| `[admission].outside_ceiling` | u32 | `1` | Sessions at once of the `band_exempt` fix lanes of one lane kind (0: no ceiling). |

`KADS_RESOURCES` also takes `psi=<percent>`, `slice_high=<GB>` and `slice_anon=<GB>` to pin the
admission readings.

## Hosted CI command contracts

Hosted CI (D-62, `kads-train/src/ci.rs`, `ci_watch.rs`, `ci_repair.rs`) has three steps, each with
its own gate. None of them pushes except the submit step's `command`, and KADS never runs
`git push` itself.

- **Submit** (`push_policy` active, `push_on` lists `promoted`): once per (train, sha). The train is
  the fix base (kv `fix_base`), so only the latest promoted train is submitted, and only while no train
  holds the lock. With `push_on` listing `candidate`, the train itself pushes its candidate sha after
  its merges and repairs (`submit_candidate`, no lock check, D-82); the same (train, sha) is then not
  pushed again as promoted. A failed push never fails the train. The scan runs first, then `command`. The attempt is recorded before any command runs, so
  a failed attempt is not retried for that sha. Clear kv `ci.status` to try again.
  With `[ci] submit_after_fixes` (D-152) both pushes are also skipped while a CI failure unit from an
  earlier run is open (see the key); the skip records nothing, so the next poll or candidate tries again.
  With `submit_after_fixes_mode = "any"` (D-153) one merged fix of the latest failing round is enough.
- **Watch** (`watch_policy` active, `[ci] enabled`): reads the runs of the last submitted candidate
  and classifies each failed run once (kv `ci.handled.<run>:<attempt>`). A failure that is not
  infrastructure queues one urgent Bug unit per signature. Its id is `ci-` plus 16 hex digits of
  SHA-256 over the run name and the failure lines, so the same failure queues once, whatever the
  number of polls.
- **Accepted repairs** (`[ci] enabled`, no policy): an accepted CI unit whose `head_after` differs
  from its pinned `ci_source_sha` gets a commit on that source and a local ref
  `fix/ci-repair-<unit>-<head12>`. Nothing is pushed or queued for the train. A repair that changes
  gate enforcement (the `[repair]` rule: under `protected_prefix`, named with a gate marker, not a
  metadata file) is refused. Each unit is decided once (kv `ci.repair.<unit>`).

**`runs_command` output.** The JSON that `gh api repos/<repo>/actions/runs?head_sha=<sha>` prints:

```json
{ "total_count": 2, "workflow_runs": [
  { "id": 123, "name": "build", "status": "completed", "conclusion": "success",
    "head_branch": "ci/m0-train-15-0123456789ab", "run_attempt": 1, "html_url": "https://..." },
  { "id": 124, "name": "quality-gates", "status": "in_progress", "conclusion": null,
    "head_branch": "ci/m0-train-15-0123456789ab", "run_attempt": 1, "html_url": "https://..." } ] }
```

Only `workflow_runs[].id`, `name`, `status`, `conclusion`, `head_branch`, `run_attempt` and
`html_url` are read. A missing `run_attempt` is 1, and a missing `conclusion` is none. A run is a
failure when its conclusion is `failure`, `timed_out`, `action_required` or `startup_failure`.

**Verdict and statuses** (kv `ci.status`, a record with `train`, `sha`, `status`, `at`, `ref`,
`detail`, `runs`). A run failure outranks everything else.

| status | meaning |
| --- | --- |
| `submitting` | The attempt is recorded and its commands are running. A crash leaves this status; it is not retried. |
| `submitted` | The push command exited 0. The runs are not read yet. |
| `scan-failed` | The secret scan did not pass, or could not run. Nothing was pushed. Notifies. |
| `push-failed` | The push command exited non-zero. Notifies. |
| `blocked` | The checkout, the argv or the config prevented the push. Nothing was pushed. Notifies. |
| `obsolete` | The fix base moved during the scan. Nothing was pushed. |
| `running` | Some required run has not completed and none failed. |
| `waiting-for-actions` | A required run has not started, or there are no runs. |
| `failed` | At least one run failed. Its failures are classified and handled. |
| `incomplete` | Every run finished, and the verdict is not green. |
| `passed` | Green, and the green runs' logs carry nonzero ctest totals. |
| `unverified-green` | Green without verified ctest evidence: no `run_log_command`, a log without ctest output, no nonzero total, or `No tests were found`. Notifies once. |

A green verdict is `passed` only when the logs of the green runs that print ctest output show at
least one nonzero total and no `No tests were found`. A log with no ctest output is ignored. If no
green run has ctest output, the verdict is `unverified-green`.

**Placeholders.** `{train}` (the fix base, `050/m0-train-15`), `{train_short}` (its last segment),
`{sha}`, `{sha12}`, `{remote_ref}` (the rendered `ref_template`, no `refs/heads/` prefix), `{base}`
(only `secret_scan`), and `{run_id}` (only the run commands). Any other `{name}` is a config
error. A placeholder used where it has no value is a refusal at run time.

**Environment.** Read and scan commands run without a shell and under `no_push_env`. A read
command that exits non-zero is an error and changes no status. The poll returns that error, and
the next poll tries again.

**Notices.** A notice is a Notify event with category `pipeline`. The `[notify]` hook delivers it.
It is sent for scan, push and checkout refusals, for each new urgent CI bug, for each infrastructure
failure, and once when a green verdict becomes `unverified-green`.
| `[notify].command` | [string] | `[]` | argv run for each notification. The text is the last argument. No shell is used (`supervisor.rs:869`). Empty disables sending. |
| `[notify].min_severity` | enum | `"pipeline"` | `info`, `digest` or `pipeline`. The hook sends each Notify event whose `severity` is at least this value (`supervisor.rs`, `notify`). The hook never sends `digest` events: the digest job sends those. Events with no known severity are not sent. |
| `[[notify.targets]]`.name | string | **required** | Target name. Unique. Names the target's queue of quiet-hours notices (kv `notify.queue.<name>`). |
| `[[notify.targets]]`.command | [string] | **required** | argv run for the notices this target takes. The text is the last argument. Empty is an error. |
| `[[notify.targets]]`.events | [string] | all six | Categories this target takes: `stall`, `recovered`, `human`, `train`, `ceiling`, `pipeline`. A notice goes to every target whose list holds its category (`supervisor.rs`, `route_notice`). An unknown name is an error. |
| `[[notify.targets]]`.min_severity | enum | unset | Severity floor for this target only. Unset uses `[notify].min_severity`. |
| `[notify].targets` | array of tables | `[]` | Per-category targets (DESIGN-ROLES §10.5). Empty keeps the single behaviour: `[notify].command` takes every category, as one implicit target named `default`. Each notice's category is its Notify event's `data.category`; an event with none is `pipeline`. |
| `[actions].train` | [string] | `[]` | Train actions a supervisor session may request over MCP (`kads_train_action`): `rerun-gate`, `drop-member`, `promote-request`, `bisect`, `repair-queue` (D-64: the same spec as `kads train repair-queue`, refused while `[repair].enabled` is false; `worktree` must be a checkout under `[repair].trees_dir`). Empty means none, and every action is refused and audited (D-47). `bisect` is named but always refused until it exists. Any other name is an error (`mcp_cmds.rs`, `run_train_action`). |
| `[actions].owner_note` | string | `""` | Why these actions are allowed. Required when `train` is not empty. |
| `[actions].expires` | date | unset | `YYYY-MM-DD`. After this day every train action is refused. Required when `train` is not empty; a past date is a warning. |
| `[reliability].stall_after` | duration | `"20m"` | Stall: ready work (a unit waiting at a step an enabled lane serves), a free enabled lane (occupancy below `max_open`), and no session start for this long. The clock starts when that state first holds, and each session start resets it. Recorded as a `stall` event (D-45, `crates/kads-cli/src/reliability.rs`). Must parse. |
| `[reliability].notify_stalls` | bool | `true` | `false` still writes the `stall` and `recovered` events but sends no notice for them. |
| `[reliability.heartbeat].tick` | duration | `"5m"` | Age past which the supervisor cycle (`kv supervisor.tick`) is stale. `kads doctor` reports a bad finding when a supervisor pid file exists and the tick is stale or missing. Must parse. |
| `[reliability.heartbeat].session` | duration | `"2h"` | Age past which the newest session start is stale (warn in doctor, bad attention in the view model). Must parse. |
| `[reliability.heartbeat].accept` | duration | `"24h"` | Age past which the newest accepted unit is stale. Must parse. |
| `[reliability.heartbeat].train` | duration | `"72h"` | Age past which the newest finished merge train is stale. Must parse. |
| `[reliability.heartbeat].quota` | duration | `"30m"` | Age past which the newest quota sample is stale. Must parse. |
| `[reliability].lane_idle_days` | u32 | `3` | `kads doctor` gives an info finding for each enabled lane with no session start in this many days (or none on record). |
| `[reliability].external_usage_pct` | f64 | `5.0` | Outside usage (D-46): a sample rise above this, with no KADS session on the account in between, is recorded as `external_usage`. |
| `[reliability].session_lost_after` | duration | `"30m"` | Lost sessions (D-46): a running session with no pid is lost after this; a pipeline unit Running with no session row returns to Waiting after it. |
| `[reliability.loop_guard].enabled` | bool | `false` | Log-content loop detector (D-68, PY `stuck_detector.py`): a running session whose recent log lines repeat (one line again and again, a block of two or more lines repeated back to back, or one error line many times among other work) gets one `[kads] looks stuck` line in session.log, once per session. Off: nothing is read (`kads-adapters/src/loop_guard.rs`). |
| `[reliability.loop_guard].action` | string | `"log"` | `"log"` writes the line only. `"stop"` also ends the session (SIGTERM, then the usual kill) with `StopReason::LoopDetected`: it counts as an attempt and restarts the session, as a context cap does. Any other value is a validation error. |
| `[reliability.loop_guard].window_lines` | usize | `600` | Log lines read from the end of the session, before normalising. Must be at least 1. |
| `[reliability.loop_guard].min_line_len` | usize | `14` | Lines shorter than this after normalising are ignored. |
| `[reliability.loop_guard].repeat_single` | usize | `12` | Identical lines in a row that make a repeat. Must be at least 1. |
| `[reliability.loop_guard].repeat_cycle` | usize | `6` | Back-to-back repeats of a block of 2 or more lines that make a cycle; also the fewest lines the check needs. Must be at least 1. |
| `[reliability.loop_guard].max_period` | usize | `6` | The longest block a cycle may have. Must be at least 1. |
| `[reliability.loop_guard].repeat_error` | usize | `8` | The same error-looking line this many times in the window makes an error loop. Must be at least 1. |
| `[reliability.loop_guard].check_every_s` | u64 | `120` | Seconds between two reads of the log. `0` checks on every poll (200 ms). |
| `[reliability.loop_guard].tail_bytes` | usize | `262144` | Bytes read from the end of the log per check. Must be at least 1. |
| `[reliability.refusal].lane_rest_s` | u64 | `600` | A session that could not start, for a reason local to its lane, rests that lane only (rest target `lane:<name>`, gate `lane_resting`; `crates/kads-job/src/rest_scope.rs`). Local means: the jail or sandbox refused to start (`bwrap`, landlock, seccomp), a missing file or prompt, a bad command line or flag, a tool or MCP config error, a runner that cannot be built, or a KADS driver error. This is the first rest; each further failed start in a row doubles it (the count is `kads health`'s, so the lane health calls failing after 3 is resting 4x this). Must be at least 1. |
| `[reliability.refusal].lane_rest_max_s` | u64 | `14400` | The longest lane rest the back-off reaches. Must be at least `lane_rest_s`. |
| `[reliability.refusal].escalate_lanes` | u32 | `2` | A refusal with no recognisable cause (the CLI exited at once with no tokens and no words KADS knows) rests the lane first. When this many different lanes on the same model have refused that way within `escalate_window`, the model rests too, for its provider's `rest_s`, and every lane on it holds at `provider_resting`. A refusal that names the provider or model (plan or usage limit, quota, rate limit, overload or outage, unknown model id, expired login, an explicit reset time) rests the model (or blocks the account) at once, as before. Must be at least 1; `1` restores the old model-wide rest for ambiguous refusals. |
| `[reliability.refusal].escalate_window` | duration | `"1h"` | The window for `escalate_lanes`. Must parse. |

**Scope.** A `blocks` or `exempt` scope has seven dimensions. Each is a list. An empty list does not
constrain.

| Dimension | Matches a lane when |
|---|---|
| `kinds` | its kind is in the list (`feature`, `bug`, `ci`, `integration`, `any`) |
| `roles` | its role is in the list (`fix`, `review`) |
| `tiers` | it lists any of the tiers |
| `providers` | any of its models is served by one of the providers |
| `lanes` | its name is in the list |
| `flags` | it has any of the flags |
| `accounts` | its account is in the list |

- For `blocks`, **every** non-empty dimension must match (AND). An empty scope matches every lane, so
  a block policy with no `blocks` stops every lane unless it is exempted.
- For `exempt`, **any** non-empty dimension that matches exempts the lane (OR). An empty `exempt`
  exempts nothing.

**Validation**

- Policy names are unique.
- `global.tick` must parse as a duration. `review.evidence_regex` must compile.
- Keys of `global.reserved` must be lane kinds.
- `effect` must be `block` or `prefer`.
- `when` and `unit_filter` must parse, and every name they read must start with a known root.
- `expires` must be a valid date. A passed date is a warning.
- Lanes and providers named in `blocks` and `exempt` must exist. Tiers named there must exist when
  any `[[tier]]` is defined.

**Example**

```toml
[global]
max_concurrent = 5
features_on = true
tick = "15s"

[[policy]]
name = "bugs-hold"
enabled = false
effect = "block"
blocks = { kinds = ["bug"] }
note = "BUGS-HOLD"

[[policy]]
name = "luna-fix-off"
effect = "block"
blocks = { providers = ["openai-codex"], roles = ["fix"] }
note = "LUNA-CAP fix=0: Luna reviews only"

[[policy]]
name = "terra-priority"
effect = "prefer"
when = "signal.terra_exclusive"
unit_filter = "unit.terra or unit.ci"
exempt = { flags = ["terra_downtime"] }
```

---

## stages.toml

Pipeline stages (`[[stage]]`): steps that are not worker lanes. Finders look for work, triage files
it, checks gate it, metrics record numbers, and notifiers report.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[stage]]`.name | string | **required** | Stage name. Unique. Referenced by schedule jobs as `stage:<name>`. |
| `[[stage]]`.kind | enum | **required** | `finder`, `triage`, `classifier`, `check`, `metric`, `notifier` or `other`. |
| `[[stage]]`.enabled | bool | `false` | A stage runs only when enabled. Note the default is off. |
| `[[stage]]`.run | string | `""` | `internal:<name>` runs built-in code. Otherwise `command` runs. |
| `[[stage]]`.command | [string] | `[]` | argv run when `run` is not `internal:`. |
| `[[stage]]`.inputs | [string] | `[]` | Named artifacts the stage reads. A triage stage reads what a finder wrote. |
| `[[stage]]`.outputs | [string] | `[]` | Named artifacts the stage writes. `signal:<name>` declares a signal: the stage's `true` or `false` output is stored as `signal.<name>` for policy expressions. Undeclared signals are ignored (`kads-stages/src/runner.rs:275`). |
| `[[stage]]`.schedule | spec | `"manual"` | `manual`, `on:<event>`, `every <duration>` or `at HH:MM`. |
| `[[stage]]`.needs.gpu | bool | `false` | The stage needs a GPU. **parsed only.** |
| `[[stage]]`.needs.account | string | unset | Account the stage runs under. Its readiness is checked before it runs (`runner.rs:103`). |
| `[[stage]]`.needs.ram_gb | f64 | `0.0` | RAM, in GB, the stage needs. |
| `[[stage]]`.on_fail | enum | `"log"` | `log`, `hold` or `notify` when the stage fails. |
| `[[stage]]`.timeout_s | u64 | `3600` | Seconds before the stage is killed. |

**Validation**

- Stage names are unique.
- `kind` and `on_fail` must be from the lists above.
- An enabled stage needs `run` starting with `internal:`, or a non-empty `command`.
- `schedule` must be one of the forms above, with a valid duration or time.

**Graph check.** A policy whose `when` or `unit_filter` reads `signal.<n>` is flagged by `kads doctor`
when no enabled stage declares `signal:<n>` (`kads-stages/src/graph.rs:21`).

**Example**

```toml
[[stage]]
name = "terra-snapshot"
kind = "check"
enabled = true
command = ["python3", "/opt/tools/terra_priority.py", "--json"]
outputs = ["signal:terra_exclusive"]
schedule = "every 5m"

[[stage]]
name = "benchmark"
kind = "metric"
enabled = true
run = "internal:benchmark"
schedule = "at 06:00"
```

---

## schedule.toml

Recurring and one-off jobs (`[[job]]`), each running a named task.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[job]]`.name | string | **required** | Job name. Unique. |
| `[[job]]`.task | string | **required** | `dispatch`, `review`, `quota-probe`, `train`, `train-watch`, `autopilot`, `digest`, `ci`, `backup`, `doctor`, `import-new` (D-84; new units pass intake, D-89), `sweep` (D-91: recovers stale records, takes in finished sweeps' findings, then starts the next sweep of the fix base; also due right after a promotion), `patrol` (D-90: one scan per run within `[patrol]`'s bounds) `clef-pass` (D-89: ranks units intake queued while Clef was unavailable) or `worktree-gc` (D-104: the worktree garbage collector, `[worktree_gc]` in repo.toml, with run-folder retention D-164; also run at once, at most every `pressure_every`, when free disk is under the floor plus `pressure_margin_gb` or a btrfs floor is broken, D-163), or `stage:<name>` to run a stage from stages.toml. |
| `[[job]]`.enabled | bool | `true` | `false` keeps the job defined but not run. |
| `[[job]]`.every | duration | unset | Repeat interval. Set exactly one of `every` or `at`. |
| `[[job]]`.at | `HH:MM` | unset | Time of day, 24-hour, in the local clock of the host. Set exactly one of `every` or `at`. |
| `[[job]]`.days | string | `""` | Days the job runs, for example `Mon-Fri`. Empty means every day. |
| `[[job]]`.jitter_s | u64 | `0` | Delay, in seconds, added to each run. **parsed only.** |
| `[quiet_hours].from` | `HH:MM` | **required** (when the table is set) | Start of the quiet window. |
| `[quiet_hours].to` | `HH:MM` | **required** (when the table is set) | End of the quiet window. At or before `from` the window crosses midnight. |
| `[quiet_hours].tz` | string | `"local"` | `local`, `UTC` or `+HH:MM`, as for the job times. |
| `[quiet_hours].urgent` | [string] | `["stall"]` | Notice categories sent at once during the window. The others are queued per target and sent together, one message per target, when the window ends (`supervisor.rs`, `route_notice` and `flush_quiet`). Each must be a category name (see `[notify.targets].events`). |
| `[[pause_window]]`.name | string | **required** | Window name, unique. It names the window in the refusal and in the skipped line. |
| `[[pause_window]]`.start | `HH:MM` | **required** | Local start of the window. |
| `[[pause_window]]`.end | `HH:MM` | **required** | Local end, exclusive. At or before `start` the window crosses midnight. Equal to `start` is refused. |
| `[[pause_window]]`.tz | string | `"local"` | `local`, `UTC`, `+HH:MM` or `Europe/London` (see Conventions). |
| `[[pause_window]]`.date | `YYYY-MM-DD` | unset | One-off: the window starts on this local date and nowhere else. Do not set it with `days`. |
| `[[pause_window]]`.days | string | `""` | Recurring days, as for `[[job]]`.days. Used when `date` is unset. |
| `[[pause_window]]`.stops | [string] | **required** | What the window stops while it is active: `dispatch` (every lane is refused with gate `pause_window`), `train` (the `train` jobs report skipped), `ci` (the `ci` jobs report skipped), or `schedule:<job name>` (that job reports skipped). Nothing already running is stopped. |
| `[[pause_window]]`.enabled | bool | `true` | `false` keeps the window in the file but inert. |
| `[[pause_window]]`.note | string | `""` | Owner note, shown in the explanation of a refused lane. |

A skipped job uses up its due time and reports `skipped: pause window '<name>' until <time>` in the
supervisor log, so it does not run late when the window ends. The dispatch refusal is explained by
`kads why` and clears at the window's end. An enabled window whose `date` has passed is a warning.

**Validation**

- Job names are unique.
- `[quiet_hours]`: `from` and `to` are `HH:MM`, `tz` parses, and every `urgent` entry is a notice category.
- `[[pause_window]]`: names unique; `start`, `end` and `tz` parse and `start` differs from `end`; at most one of
  `date` or `days`; `stops` is not empty and each stop is `dispatch`, `train`, `ci`, or `schedule:<name>` of a
  defined `[[job]]`.
- Exactly one of `every` or `at` must be set.
- `every` must parse as a duration. `at` must be `HH:MM`. `days` must parse.
- `task` must be one of the names above, or `stage:<name>` naming a stage that exists.

**Example**

```toml
[[job]]
name = "dispatch"
task = "dispatch"
every = "15s"

[[job]]
name = "digest"
task = "digest"
at = "09:00"
days = "Mon-Fri"

[[job]]
name = "benchmark"
task = "stage:benchmark"
at = "06:00"
```

---

## Condition expressions

Used by `[[lane]].when`, `[[policy]].when` and `[[policy]].unit_filter`. The grammar is in
`crates/kads-core/src/expr.rs`. A `when` that does not parse is a validation error.

### Grammar

```text
expr    := or
or      := and ( "or" and )*
and     := not ( "and" not )*
not     := "not" not | cmp
cmp     := atom ( ( "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" | "starts_with" ) atom )?
atom    := name | "string" | 'string' | number | "true" | "false"
         | "(" expr ")" | "[" atom ( "," atom )* "]"
```

- **Names** are dotted: `unit.pct`, `policy.bugs-hold`, `account.work.limited`. A name starts with a
  letter or `_` and continues with letters, digits, `_`, `.` or `-`. A hyphen inside a name is part
  of the name, so `policy.bugs-hold` is one name.
- **Numbers** may be negative and may contain a decimal point.
- **Lists** are `[a, b]`. `[]` is empty.
- An **empty** expression is true.
- `not` applies to the comparison that follows it: `not a == b` is `not (a == b)`.
- `in` with a list tests membership. `in` with a string tests whether the string contains the value.
- `starts_with` is a string prefix test: `unit.cluster starts_with "gui-"` is true when the left string
  begins with the right one. It is case-sensitive (as Python `startswith`), so `"GUI-menu"` does not
  start with `"gui-"`. The empty prefix matches every string. It is a keyword, so a name cannot be
  `starts_with`. When either side is not a string, the test is false: a number, a boolean, a list or
  a missing name (`unit.cluster` on a unit with no `cluster` key) never has a prefix. Its negation is
  true, as for any false comparison.
- `==` and `!=` compare strings without regard to ASCII case, numbers by value, and booleans
  directly. A missing name equals only another missing name.
- `<`, `<=`, `>` and `>=` apply to numbers. A string or boolean is read as a number when it can be.
  Otherwise the comparison is false.
- **Truth.** `true` is true. A number is true when non-zero. A string or list is true when non-empty.
  A missing name is false.

### Roots

`KNOWN_ROOTS` is `policy`, `lane`, `unit`, `signal`, `account`, `time` and `queue`.
Validation rejects any other root, so `when = "train.running"` is an error. Lane flags are read as `lane.<flag>`, not as a `flag` root.

Which roots are populated depends on where the expression is evaluated:

| Where | `lane.*` | `unit.*` |
|---|---|---|
| `[[lane]].when` (gate `policy_hold`) | yes | missing |
| `[[policy]].when` | missing | missing |
| `[[policy]].unit_filter` | yes (the lane being judged) | yes (the candidate unit) |

| Root | Reads | Notes |
|---|---|---|
| `policy.<name>` | true when the named policy is in force: enabled, not past `expires`, and its `when` is true | A chain of policy references stops after 4 levels, and a reference beyond that is false. A referenced policy is evaluated with no lane and no unit. |
| `lane.name` | the lane's name | string |
| `lane.kind`, `lane.role` | the lane's kind or role | string |
| `lane.account` | the lane's account | string, empty when none |
| `lane.slot_group` | the lane's slot group | string |
| `lane.urgent_only` | the lane's `urgent_only` | bool |
| `lane.<other>` | true when the lane has the flag `<other>` | Any other name is treated as a flag, so `lane.terra_downtime` is the flag test. Names are not validated. |
| `unit.id` | the unit id | string |
| `unit.kind` | unit kind (`feature`, `bug`, `claim`, `port`, `integration`, `test-fix`, `doctor`) | string |
| `unit.tier` | the unit's tier, empty when none | string |
| `unit.status` | the unit's status, for example `queued`, `in-qa`, `rework` | string |
| `unit.urgent`, `unit.ci` | the unit's urgent or CI flag | bool |
| `unit.pct` | the unit's difficulty percentile | number, `0.5` when unset |
| `unit.priority` | the unit's priority | number |
| `unit.<key>` | the unit's stored data under `<key>` | Booleans, numbers and strings only. Arrays, objects and null are missing. For example `unit.terra`. |
| `signal.<name>` | the stored signal `<name>`, true when its value is `true` or `1` | Missing when no stage has set it. Set by stage outputs named `signal:<name>`. |
| `account.<name>.limited` | true when the account is not admitted, judged without urgency | Uses the same admission as the gates. |
| `account.<name>.ok` | true when the account is admitted, judged without urgency | Opposite of `.limited`. |
| `time.hour` | hour of the day, 0 to 23, on the host's local clock | number. Not the zone in any config. |
| `time.weekday` | `Mon` to `Sun`, on the host's local clock | string |
| `queue.ready` | count of units in a fix-dispatchable state (`queued`, `rework`, `retry`, `precheck`) | number |
| `queue.review` | count of units awaiting review (`in-qa`, `feature-verify`) | number |
| `queue.running` | count of running sessions | number |

**Examples**

```text
not policy.terra_active or lane.terra_downtime
unit.kind == "feature" and unit.pct < 0.5
account.personal.limited and lane.account in ["work", "spare"]
time.hour >= 22
queue.review > 20
```

---

## Gates

The dispatcher evaluates the lanes in order: ascending `cost_rank` (lanes without one last), then
`priority`, then the lane dispatched longest ago. With `[admission] enabled` (D-136) the next lane is
chosen afresh after every start: band-exempt fix lanes (CI fixes, ports) first, then the banded fix
lanes, the band furthest below its fair share first (under its `band_floor` before at it, then the
fewest running sessions per unit of `[[band]].share`), then other fix lanes, then the other lanes
(reviews, ...), and `overflow` lanes last; ties keep the order above. For each lane it runs the gates
below in this order. The first gate that refuses is recorded for the lane, with its reason, its
numbers and the key that would change the outcome. `kads why` prints that record. If every gate
passes, the lane gets a `start` result naming the unit it would take. The order is `GATES` in
`crates/kads-dispatch/src/engine.rs`: the lane's own conditions first and the shared capacity gates
(`CAPACITY_GATES`, from `global_cap` on) last, so a lane is explained by its real cause and a full cap
is named only when nothing else holds it (P0-2, D-137).

| # | Gate | Refuses when | Keys that change the outcome |
|---|---|---|---|
| 1 | `enabled` | the lane is disabled | `[[lane]].enabled` |
| 2 | `pause_window` | an active `[[pause_window]]` stops dispatch (D-66) | `schedule.toml` `[[pause_window]]` |
| 2b | `network` | D-176: the last network probe (kv `net.probe`, written by the live supervisor) reached none of `network_probe_hosts`. The reason names when the outage began, the last probe and each host's error. Passes with no probe, with a probe older than 3 x `network_probe_every_s` + 60 s, and with `network_gate = false`. Not a wait by design: the stall detector names it after `stall_after` | `[resources].network_gate`, `network_probe_hosts`, `network_probe_every_s` |
| 3 | `policy_hold` | (a) the lane is a feature lane and `features_on` is false; (b) the lane's `when` is false or does not parse; (c) an in-force `block` policy's `blocks` scope matches the lane and its `exempt` scope does not | `[global].features_on`; `[[lane]].kind`, `[[lane]].when`; `[[policy]]` `enabled`, `effect`, `when`, `blocks`, `exempt`, `expires` |
| 4 | `sweep_gate` | while the Terra gate is exclusive (its snapshot says Terra findings or sweeps are open), the lane has no Terra unit or exempt unit to take. Terra units, and exempt units when no Terra unit is available, pass. Off, not exclusive, or `mode = "advisory"` (D-81: never refuses, the advisory line says what enforce would hold), it always passes | `[sweep_gate].enabled`, `item_filter`, `exclusive_exempt`, `kinds`, `activate_after_train`; `kads train sweep` and `kads train sweep-run` record the sweeps |
| 5 | `slot_group` | another lane in the same `slot_group` holds a slot: it has a running session, or it holds a unit in review and sets `holds_slot_in_review` | `[[lane]].slot_group`, `[[lane]].holds_slot_in_review` (D-01) |
| 6 | `max_open` | the lane already holds `max_open` units (running sessions, starts planned this tick, and review holds when `holds_slot_in_review` is true), or it has reached `max_new_units` and holds no rework | `[[lane]].max_open`, `[[lane]].holds_slot_in_review`, `[[lane]].max_new_units` |
| 7 | `account_available` | the lane's account, or another account its models run on, is unknown, disabled, under an identity block, or under a manual block | `[[account]].enabled`; `expect_identity` (a mismatch at session start sets the identity block); `kads account block` / `unblock` |
| 8 | `account_protect` | D-131: a new session on the account (or on the failover target of the lane's quota-blocked account) could put usage in a five-hour window that overlaps an `[[account.protect]]` interval: (a) it is inside one; (b) the active window ends after the next protected start, or the session (its lane's sandbox `limits.wall`, five hours when none) would outlast the window; (c) no window is active and one opened now would end after the next protected start; (d) no fresh five-hour sample (within `stale_after_s`, whatever `on_stale`) and the next protected start is less than 5 h + wall away. (b)-(d) apply only when `now + wall + 5h` reaches the next protected start (D-134): before that horizon every start is admitted, since any window the session touches or rolls into resets by then. `kads quota show` judges the account with the shortest wall of the enabled lanes that can start on it (own account, failover target or side account), five hours when none can. The reason names the rule and the next allowed time; urgency does not lift it. For a failover target the reason reads `<lane account verdict>; failover to <target> refused: <target> protected ...` | `[[account.protect]]`; `[[sandbox]].limits.wall` |
| 9 | `weekly_reserve` | D-132: the account's (or the failover target's) `seven_day` used % is at or above `100 - reserve`, reserve = `margin_pct` + rate x protected hours left before the sample's `resets_at` | `[account.weekly_reserve]` |
| 10 | `account_brake` | the account's five-hour window is at or above its brake, and the lane is not urgent | `[[account]].brake_five_hour_pct`; `[[account.period]]`; `[[quotas.window]].brake_pct` |
| 11 | `quota_window` | the account is limited (usage at `limit_pct` or a limit block), stale with `on_stale = assume_limited` (`use_last` never refuses on age, D-81), under an infrastructure block, or under a reserve block | `[defaults].stale_after_s`, `on_stale`, `limit_pct`; `[[window]]` `limit_pct`, `stale_after_s`, `on_stale`, `probe`; `[[probe]]` |
| 12 | `pace` | D-54: the `[[pace]]` level of the lane's account caps this kind of start (see `[[pace]]`) | `[[pace]]` |
| 13 | `lane_resting` | the lane itself is resting (rest target `lane:<name>`): a session on it could not start for a reason local to the lane (its jail or sandbox profile, a missing prompt or program, a bad command line, a tool or MCP config error, a runner that cannot be built, a KADS driver error), or refused with no recognisable cause. The reason names the cause. Other lanes on the same models are not held (stream/rest, `crates/kads-job/src/rest_scope.rs`) | `[reliability.refusal]` `lane_rest_s`, `lane_rest_max_s` (the back-off), `escalate_lanes`, `escalate_window` |
| 14 | `provider_resting` | a model of the lane is `retired`, or the model or its provider is resting (a refusal about the provider or model, provider trouble, a limit with no account, an ambiguous refusal that `escalate_lanes` lanes on the model share, or `stall_rest_after` stalls on the model within `stall_window_s`) | `[[model]].retired`; `[[provider]].rest_s`, `limited_rest_s` set the rest after trouble or a limit; `stall_rest_after`, `stall_window_s` when repeated stalls rest the model (D-175) |
| 15 | `model_slots` | a model of the lane has `slots` sessions in use (running sessions that record the model, plus starts planned this tick on a lane that runs it). Or the unit picked for the lane has a `slots_by_kind` limit for its kind on a model of the lane, and that limit is 0 or is reached | `[[model]].slots`, `[[model]].slots_by_kind` |
| 16 | `schedule_block` | a model of the lane is inside a `[[model.block]]` window, counting `lead_min` minutes before it | `[[model]].lead_min`; `[[model.block]]` `days`, `from`, `to`, `tz` |
| 17 | `queue_has_work_for_tiers` | no unit is selected. A fix unit must be in a fix-dispatchable state, not held by another existing lane, accepted by the lane's `kind`, in one of the lane's `tiers` (a unit with no tier needs `max_pct` or `urgent_only` on the lane), urgent if `urgent_only`, at or below `max_pct`, with dependencies integrated, a ready packet, and not removed by a `prefer` policy. A review unit must be awaiting review, accepted by `kind`, not excluded by review diversity, and not removed by a `prefer` policy | `[[lane]].kind`, `tiers`, `urgent_only`, `max_pct`; the unit's status; `[review.diversity]`; `[[policy]]` with `effect = "prefer"` |
| 18 | `claim_conflict` | every candidate for this lane was already claimed by an earlier lane this tick | `[[lane]].priority`, `kind`, `tiers`. Units go to the first lane in evaluation order |
| 19 | `global_cap` | for a fix lane: running fix sessions reach `max_concurrent`, or the slots left after reserves for other kinds are used up. For a review lane: running reviews reach `max_reviews` With `[admission] enabled` the fix cap is `[admission].ceiling` when set (else `max_concurrent`) and is only a safety ceiling | `[global].max_concurrent`, `[admission].ceiling`, `[global].max_reviews`, `[global].reserved` |
| 20 | `account_cap` | D-135, admission on: the account the lane would start on runs `account_caps.<account>` sessions (running plus planned, any role) | `[admission].account_caps`
| 21 | `outside_ceiling` | D-136, admission on, a `band_exempt` fix lane (CI fixes, ports): the exempt lanes of its lane kind already run `outside_ceiling` sessions | `[admission].outside_ceiling`
| 22 | `band_capacity` | D-95, banded lane without `band_exempt`: its band already runs as many fix sessions as its slots (share, less what it lent, plus what other bands lent it). The reason names what was lent and borrowed. Admission on: never refuses (`band_floor` and the deficit order replace it) | `[[band]].share`, `[bands].lend` |
| 23 | `band_floor` | D-136, admission on, a fix lane that is not `band_exempt` and whose own band is at or above its floor: after its reserve the memory headroom would be less than what the floors not yet met need: `band_floor` slots of every other band with startable work (each at the largest reserve of that band's startable lanes) and `review_floor` reviews while a review lane could start. The reason names each floor kept | `[admission].band_floor`, `review_floor`
| 24 | `review_backlog` | for a fix lane: running fix sessions reach the cap set by the backlog of units awaiting review | `[autoscale].enabled`, `backlog_slow`, `backlog_hold`; `[global].max_concurrent` (D-09) |
| 25 | `build_pool` | D-66, a session that builds: `max_builds` builds (running, planned this tick, merge trains) are in use | repo.toml `[build_pool]` |
| 26 | `memory_pressure` | D-135, admission on: `/proc/pressure/memory` `some avg60` is at or above the threshold. Unreadable PSI does not refuse | `[admission].psi_some_avg60_pct`
| 27 | `memory_budget` | D-135, admission on: Σ reserve(running) + Σ reserve(planned this tick) + reserve(lane) is above the budget `min(slice MemoryHigh − build_pool_gb − train_gb while a train runs, MemAvailable − ram floor + resident)`. The reason prints the sum, the lane's reserve and where it came from, and the budget's arithmetic. Unreadable RAM fails closed | `[admission]` `fix_gb`, `review_gb`, `subagent_gb`, `learn*`, `build_pool_gb`, `train_gb`, `slice_high_gb`, `ram_floor_gb`; `kads-sessions.slice` `MemoryHigh`
| 28 | `ram_floor` | available RAM minus the floor minus RAM planned this tick is less than the lane's need. Unreadable RAM fails closed. Admission on: never refuses (`memory_budget` / `disk_budget` replace it) | `[resources].ram_floor_gb`, `ram_floor_gaming_gb`, `gaming_command`; `[[lane]].needs.ram_gb` |
| 29 | `disk_budget` | D-135, admission on: free disk − Σ disk reserve of the running and planned sessions − the lane's disk reserve is below the floor. Unreadable disk fails closed | `[admission]` `disk_floor_gb`, `disk_fix_gb`, `disk_review_gb`; `[[lane]].needs.disk_gb`
| 30 | `disk_floor` | the lane needs disk, or the floor is set, and free disk minus the floor is less than the need. Unreadable disk fails closed. With the floor at its default of 40 GB, a lane is refused whenever free disk is below 40 GB. Admission on: never refuses (`memory_budget` / `disk_budget` replace it) | `[resources].disk_floor_gb`, `disk_path`; `[[lane]].needs.disk_gb` |
| 30b | `btrfs_floor` | D-163: the filesystem of `disk_path` (else the worktree root) is btrfs and its metadata headroom is below `btrfs_metadata_floor_gb` or its unallocated space below `btrfs_unallocated_floor_gb`. The reason names the floors broken and the numbers; the fix hint is the balance command. Not btrfs, or sysfs unreadable: passes. Applies with admission on or off. One of the capacity gates | `[resources].btrfs_metadata_floor_gb`, `btrfs_unallocated_floor_gb`, `disk_path` |
| 31 | `start_gap` | D-154: a provider the lane's sessions start on (its runner models' `[[provider]]`) started a session less than its gap ago: a start planned earlier this tick, a running or in-flight session, a `sessions` row of the last hour, or a lane's `last_dispatch`. Reason: `provider <p> started <unit> (lane <l>) 12s ago; next start allowed in 18s (<key>)`, with `until` at the end of the gap. A wait, not a fault: no rest, no failure count, and the stall detector treats it as a wait by design (`kads-cli/src/reliability.rs` `waits_by_design`). Last of the gates and one of the capacity gates the band and review probes skip | `[global].provider_start_gap_s`, `[[provider]].start_gap_s` |

If every gate passes, the lane gets a `start` result. It records the unit, the account, whether failover
was used, and the models.

**Notes.** The `repo.toml` `[[gate]]` entries are a different mechanism: they are the train's bar
gates, run before a train promotes. They are not the dispatch gates above.

---

## Adapter clef

`adapter = "clef"` runs one session as one HTTP request to a local Clef model (`crates/kads-adapters/src/clef.rs`).
No process starts, so the session has no worktree, no sandbox wrapper, no tools and no resume. The provider has no
`command`; its `url` is the endpoint.

- The session prompt must be one JSON object `{"state": {...}, "questions": {...}}`. Anything else is a
  `DriverError` before any network call.
- The request body is `{"model": <the model id>, "state": ..., "questions": ...}`. The session text is the
  response's `answers` object, after a check that its keys are the question keys and each answer has its type's
  value (`noul` a number in [0, 1]; `score` a number in [0, criteria-1]; `choice` a `probabilities` object keyed by
  the criteria, values in [0, 1]).
- Infrastructure (`Transient`, never an attempt): the model is not in `/api/tags` (when `check_model`), the server
  is down, or no POST attempt returned a usable answer.
- The PY values are the defaults: `url`, `retries = 4`, `retry_backoff_s = 3`, `timeout_s = 300`.
- The contract, the PY files it was read from, and the manual check: `spec/REAL-TRIAL.md`, "Clef contract".

## Adapter vibe

`adapter = "vibe"` runs the Mistral Vibe CLI headless (`crates/kads-adapters/src/vibe.rs`, checked against vibe 3.1.4,
D-146). With a provider `command` of just `["vibe"]` the default tail is `--workdir {cwd} --trust --output streaming
--output-dir <run>/vibe --model {model} --thinking {effort} --resume {resume} -p`, and the prompt goes on stdin. A resume
drops `--model` and `--thinking` (Vibe refuses them on a resumed session).

- The adapter always adds `--auto-approve` (the jail is the boundary), `--disabled-tools ask_user_question`, and for a
  read-only session (a reviewer) `--disabled-tools write_file --disabled-tools edit`; bash stays, the jail binds the
  worktree read-only. `max_requests` becomes `--max-turns`; a wall cap becomes `--time-limit` one minute inside it.
- Login: the account's `config_dir` is `VIBE_HOME` and `VIBE_TEST_DISABLE_KEYRING=1` is set, so Vibe reads
  `MISTRAL_API_KEY` from `$VIBE_HOME/.env`. A jail with `env.allow` must list `VIBE_HOME`; give the provider
  `VIBE_TEST_DISABLE_KEYRING` in its `env` (provider env keys pass the allowlist) and put `{account}` in `fs.write`.
- The effort is passed to `--thinking` as written; the model must list that level (DeepSeek on Mistral: none, low,
  high, max; Mistral Large 4: low, medium, high). An unknown level or model is a refusal (exit 1).
- Usage comes from `<run>/vibe/export.json` (the stream carries none): the run's `usage` plus its subagents',
  `cached_input_tokens` counted as `cache_read`. When the export prices nothing (`cost_usd` 0, a catalog model) the
  model's `[[model]].price` costs it. `context_cap` and `cost_cap_usd` cannot stop a running session.
- Outcomes: `error.code` `usage_limit` or `model_billing_denied` (HTTP 402, the plan allowance spent) is a `monthly`
  limit until 00:00 UTC on the 1st of the next month unless the message names a reset; `rate_limit` (429 after Vibe's
  retries) is a limit with no window; `turn_limit` is a request-cap stop; `deadline` is a wall timeout;
  `infrastructure_failure`/`aborted` are transient; "Invalid API key" with nothing spent is an account error.

## Command templates

Two kinds of template exist. They use different rules.

### Provider command templates

`[[provider]].command` is expanded for each session (`crates/kads-adapters/src/template.rs`).

| Placeholder | Value |
|---|---|
| `{model}` | the model id |
| `{effort}` | the effort, empty when none is set |
| `{cwd}` | the working directory |
| `{out}` | the path where the session writes its final report |
| `{session_out}` | path of the session's record file, inside the run directory (`kads-adapters/src/opencode.rs:45`, `codex.rs:60`) |
| `{mode}` | `write` or `read-only` |
| `{mode_sandbox}` | `danger-full-access` in write mode, `read-only` otherwise |
| `{readonly_flag}` | empty in write mode, `--read-only` otherwise |
| `{resume}` | the resume id, empty when there is none |
| `{tools}` | the session's tools joined with commas (a duet lead's read-only set), empty when it names none; the claude adapter then uses its lean set (`Read,Edit,Write,Bash,Grep,Glob,WebSearch,WebFetch`, or `Read,Grep,Glob,Bash,WebSearch,WebFetch` read-only). `--tools` limits built-in tools only: the tools of `--mcp-config` servers stay available (D-147) |

- Substitution is a single left-to-right pass. A substituted value is never rescanned for
  placeholders. Unknown placeholders such as `{nope}` are left as written.
- **Dropping.** The following elements are removed after substitution:
  1. an element containing `{resume}` when there is no resume id;
  2. an element that expands to nothing, when the raw element was not empty. For example `{effort}`
     when no effort is set, or `{readonly_flag}` in write mode;
  3. a dropped element takes the element directly before it when that element starts with `--` and
     contains no `{`. So `["--session", "{resume}"]` disappears as a pair.
- A literal empty element is kept.
- The prompt always goes on stdin.

**Default tails.** When the command is empty or has no `{`, the adapter appends its default tail:

| Adapter | Default tail |
|---|---|
| `claude` | `-C {cwd} -o {out} -s {mode_sandbox} -` |
| `opencode` | `--model {model} --session {resume}` |
| `codex` | `-C {cwd} -o {out} --effort {effort} {readonly_flag} -` |

### Repository and train templates

These are plain text replacements. They do not use the rules above.

| Key | Placeholders | Replaced with |
|---|---|---|
| `[branches].bug`, `feature`, `port`, `integration`, `train` | `{id}`, `{target}`, `{n}` | the unit id, the target branch, the train number (`{n}` in `train.rs:252`) |
| `[commands].test_focused` | `{tests}` | a test name (`train.rs:645`) |
| `[train].bar_command` | `{jobs}` | the bar job count (`train.rs:369`) |
| `[train].full_build_command` | `{jobs}` | the bar job count (D-103) |
| `[train].alone_command` | `{test}`, `{test_re}` | the test name, and `^name$` with regex metacharacters escaped (D-114) |
| `[train].after_promote` (argv entries) | `{base}`, `{sha}`, `{worktree}` | the promoted branch, its commit, the train worktree (D-166) |
| `[negctl].build_command` | `{targets}` | an empty string (`checks.rs:207`), so no targets are passed |
| `[negctl].test_command` | `{regex}`, `{junit}` | the test selector and the JUnit report path (`checks.rs:210-212`) |

---

## Legacy file to key

The Python pipeline kept its settings in JSON files and presence flags under `qwen/`. Mapping:

- `kads import-legacy` imports **state** into the store: units, accepted results, account blocks
  from the `CLAUDE-*-UNTIL` files, usage samples and `FIX-BASE`. It also seeds the train ledgers
  (D-64): the version ledger from `TRAIN-VERSIONS.json` and the verified-repair queue from
  `merge/SOL-REPAIRS.json`, so `[train.versions]` needs no `seed`. It does not write configuration.
- Presence flags become `kv` entries `legacy.flag.<NAME>` = `present` (`kads-cli/src/import.rs:56`,
  `:1335`). No code outside `import.rs` reads them. **A legacy flag therefore has no effect on
  dispatch.** The table gives the config key or command that does the job now.
- Each knob file maps by hand.

| Legacy file or flag | kads equivalent | Notes |
|---|---|---|
| `LANES.json` | `lanes.toml`: `name`, `enabled`, `runner.model`, `runner.effort`, `tiers`, `account`, `flags` (for example `difficulty_ladder`, `terra_downtime`), `max_pct` and `urgent_only` (for bug queue lanes) | Bug queue lanes become `kind = "bug"` with `max_pct` or `urgent_only` (D-13, D-17). `max_concurrent` becomes `[global].max_concurrent`. `work_after_personal_limit` becomes a `[[policy]]` with a `when` on `account.personal.limited` (the example's `work-after-personal`). |
| `MULTI-SESSION.json` | `[[model]].slots` (`"<model id>": n`) and `[[model]].slots_by_kind.feature` (`kind_sessions.<model>.feature`) | Both are enforced by gate `model_slots`. `spec/areas/03-accounts-quotas-models.md` section 6 lists the legacy keys. |
| `MODEL-SCHEDULE.json` | `[[model]].lead_min` (`lead_minutes`); `[[model.block]]` (`days`, `from`, `to`, `tz`) (`models.<id>.tz`, `blocked[]`) | Block windows are enforced by gate `schedule_block`. |
| `CLAUDE-ACCOUNT-LIMITS.json` | `[[account]].brake_five_hour_pct` (`accounts.<acct>.five_hour_brake_percent`); `[[account.period]]` (`protected_work_periods[]`) | Period fields keep their names. |
| `AUTOSCALE.json` | `[autoscale]`: `enabled`, `backlog_slow`, `backlog_hold`. `ram_floor_gb` and `ram_floor_gaming_gb` go to `[resources]`. `ram_*_gb` per session goes to `[[lane]].needs.ram_gb` | The `haiku_review_*` and `luna_review_*` counts have no key. Review lanes are declared explicitly as `role = "review"` lanes (D-08). |
| `WORKFLOW.json` | `[budgets]`: `enabled`; `implementation_attempts_per_checkpoint`; `max_new_model_sessions` becomes `max_new_sessions`; `max_diagnostics`; `max_integration_sessions`; `max_auto_revives`, `diagnostic_retry_after_h` (its `autopilot` keys) | `priority_recovery.*` has no key. |
| `QA-FIX.json` | `[review.small_fix]`: `enabled`; `max_lines` becomes `product_lines`; `max_files` becomes `product_files`; `max_test_lines` becomes `test_lines`; `max_test_files` becomes `test_files`; `max_commits` becomes `commits` | The legacy key names come from `spec/areas/02-run-job-and-qa.md:256`, a source outside the list this file was built from. They were not checked against the Python. |
| `FEATURE-LADDER.json` | `[[tier]]` with `kind = "feature"`: `name`, `model`, `effort`, `below` (from `tiers[]`); `[ladder].feature` | The file's `enabled` has no key. The tiers replace it. `minimum_rank_cohort`, `preparer_*` and `require_prepared_rank` have no key. The percentile cut points are used by import only (D-18). |
| `duet.json` | `[limits]`, `[lean_tools]`, `[profile.<name>]`, `[pairing.<name>]` | The example `pairings.toml` is the mapping. A lane reaches a pairing through `runner.pairing`. |
| `TERRA-PRIORITY.json` | `[sweep_gate]` (D-57): `enabled`, `activate_after_train` (26), the two sweep kinds, `item_filter`, `exclusive_exempt` (the two 2026-11-10 allowances as feature units on the work account or the Claude ladder lanes), `summary` (the Python SUMMARY path). The instance policy.toml uses it. `examples/zene` still has the older `[[policy]]` `terra-priority` (`effect = "prefer"`, `when = "signal.terra_exclusive"`) with a `[[stage]]` for `signal:terra_exclusive`, and its test home depends on that. | The unported `unit.ci` term is not in `item_filter`. The `work_account_feature_downtime` and `claude_feature_ladder_during_terra` flags are not read: the allowances live in `exclusive_exempt`. |
| `LUNA-CAP` (`fix=N qa=M`) | `fix=0`: a `[[policy]]` that blocks `roles = ["fix"]` on `providers = ["openai-codex"]` (the example's `luna-fix-off`). `qa=M`: `max_open = M` on the Codex review lane (the example's `luna-qa` uses 3) | A non-zero `fix` ceiling has no example. The nearest key is `max_open` on the fix lanes that run on that provider. Not checked against the Python. |
| `BUGS-HOLD` (file) | `[[policy]]` `bugs-hold`: `effect = "block"`, `blocks = { kinds = ["bug"] }`, `enabled = true` | The example ships it disabled. The legacy "past hold" model list has no key. |
| `FEATURES-ON` (file) | `[global].features_on` | Presence means `true`. Absence means `false` in the old pipeline. `features_on` defaults to `true`, so set it explicitly. |
| `PATROL-HOLD` (file) | `[[stage]]` `patrol-finder` with `enabled = false` (the example's way to hold the patrol) | No file key. |
| `AUTOPILOT-OFF` (file) | `kads autopilot off` (sets the store key `autopilot.off`). `kads autopilot on` clears it | Not a config key. `autopilot.rs:9`. |
| `STOP`, `STOP-FIX`, `STOP-QA` (files) | `kads stop` (D-12) | Not config keys. There is one supervisor, so there is no per-loop stop (D-08, D-12). |
| `REVIEW-DIVERSITY.json` | `[review.diversity]`: `enabled`, `mode`, `max_wait_h` | `families` has no key. Family comes from `[[model]].family`. |

---

## Roles model: agents.toml, roles.toml, pipeline.toml, sandboxes.toml

Design: `spec/DESIGN-ROLES.md`. Decisions D-26 to D-28 in `spec/DECISIONS.md`. The four files are
optional and load with the others. They are listed in `ROLE_FILES` (`crates/kads-core/src/config/mod.rs`),
not in `FILES`, so `kads init` still writes exactly the ten files.

- **Classic default.** With neither `roles.toml` nor `pipeline.toml`, the embedded
  `crates/kads-core/src/config/classic.toml` supplies the roles `fix`, `review` and `integrate` and
  the pipeline `classic`. `ConfigSet.classic_default` is then true. `roles.toml` and `pipeline.toml`
  must be given together; one alone is an error.
- **Agent names in roles.** A role's `agents` entries are a declared `[[agent]]`, `pairing:<p>` (the
  pairing as a lead agent with a `partner` subagent) or `lane:<l>` (the lane's own runner).
- **Status map.** `[status_map]` maps each `UnitStatus` string to `"step:state"`. The state is one of
  `pending`, `waiting`, `running`, `held`, `done`, `dropped`, `failed`. The step is a declared step or
  one of the pseudo-steps `complete`, `hold`, `fail`, `drop`. The classic mapping is in `classic.toml`.
- **Checks when roles.toml and pipeline.toml are given.** The classic default is not checked on load;
  a test checks it. Otherwise validation reports:
  - Targets: every `next` and `else` value is a step, `complete`, `drop`, `fail`, `hold` or
    `hold:<reason>`. `join` is empty or `all-children`.
  - Outcomes: every outcome of a step's role has a `next` key, unless `next` has `"*"`. A `next` key
    the role does not declare is an error, unless it is a reserved key (below). A role's outcomes are
    its `outcomes`, else the `outcome` enum of its output schema, else the kind's defaults.
  - Reserved `next` keys: `exhausted`, `diagnose`, `children-done` and `*`. The router reads them itself,
    so any step may declare them whether or not its role declares them. Their targets are checked like
    every other target.
    - `exhausted` is taken when the step's `max_rounds` is exceeded. Without it the unit holds.
    - `diagnose` is taken at the implementation checkpoint, when the issue ledger says a diagnostic is
      needed (D-44). Without it a generic step holds, and the hold names the fix.
    - `children-done` is taken by a parent with `join = "all-children"` once every child has settled.
      Without it the parent completes.
    - `*` routes every outcome that has no key of its own. With it, a missing outcome key is not an error.
  - Gates: `when` needs `else`. `when`, `input`, `select_expr` and a subagent's `when` must parse and
    start with a known root (`channel`, `run`, `prev`, `now` and `step` are included).
  - Graph: every step is reachable from `entry`. Every cycle holds a step with `max_rounds` or
    `budget.sessions`.
  - Files: each `prompt` file of a role, agent or subagent exists. A role's `output` schema exists,
    parses as JSON and uses only the supported JSON Schema keywords.
  - Engines: `engine` is `generic`, `builtin:fix`, `builtin:review`, `builtin:diagnose`, `command` or
    `internal:<name>`. `command` needs a `command`. A `human` role has no agents and no engine (`engine = ""`).
    A `check` role names an `internal:<name>` or `command` engine, not `generic`. A `generic` role with
    no agent needs a lane that serves it; the lane's runner then supplies the agent.
  - Checks: each name in a role's `checks` is `internal:submit_check` or `internal:negctl`.
  - Warnings (the load still succeeds): a work, review, scan, decide or integrate role that no enabled
    lane serves; an agent with no sandbox and without `unsandboxed = true`; a sandbox with backend `none`.

### agents.toml

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[agent]]`.name | string | **required** | Agent name. Unique. |
| `[[agent]]`.runner | table | `{}` | `pairing` or `model` (and `effort`), as for lanes. Exactly one of `pairing` or `model` is required. |
| `[[agent]]`.account | string | unset | An account in accounts.toml. Required when the runner is a claude model. |
| `[[agent]]`.prompt | string or array | `[]` | Prompt files, prepended to the role prompt. A single string is accepted. |
| `[[agent]]`.tools | array | `[]` | Tool allowlist handed to the session. |
| `[[agent]]`.sandbox | string | unset | A `[[sandbox]]` name in sandboxes.toml. |
| `[[agent]]`.unsandboxed | bool | `false` | Allows `backend = "none"` for this agent, with a note. |
| `[[agent]]`.context_cap | u64 | unset | Context ceiling, in tokens. |
| `[[agent]]`.max_requests | u32 | unset | Request cap for one session. |
| `[[agent]]`.cost_cap_usd | f64 | unset | Cost cap for one session, in USD. |
| `[[agent]]`.note | string | `""` | Free text for people. |
| `[[agent]]`.duet_prompts | table | `{}` | Prompt files a duet renders for its turns instead of the built-in text (D-61). Keys `plan`, `review`, `retry`, `final` (the lead) and `worker`, each a path relative to the config directory, all optional. Read only when the agent's runner names a `pairing`; an agent running a model ignores it. Each file is a minijinja template rendered with the unit's context and the `duet` object of the turn (`duet.brief`, `duet.packet`, `duet.lead_resumed`, ...); `vars.max_packets_per_plan` and `vars.worker_max_requests` are the duet's limits. Checked by `kads config check`: the file must exist and render with every `duet` key set. |
| `[[agent.subagent]]`.name | string | **required** | Name the parent calls. Unique within its agent. |
| `[[agent.subagent]]`.runner | table | **required** | As `[[agent]]`.runner. |
| `[[agent.subagent]]`.prompt | string or array | `[]` | Prompt files for the subagent. |
| `[[agent.subagent]]`.mode | enum | `delegate` | `delegate`, `verify`, `scout` or `parallel`. |
| `[[agent.subagent]]`.max_calls | u32 | `5` | Calls allowed per parent session. At least 1. |
| `[[agent.subagent]]`.budget | table | `{}` | `tokens` (u64) and `usd` (f64) caps for the subagent. |
| `[[agent.subagent]]`.when | expression | `""` | Offer the subagent only when the expression is true. Evaluated when the parent calls the subagent (`subagent.rs`): a false expression refuses the call for that unit. An empty `when` always offers it. |
| `[[agent.subagent]]`.tools | array | `[]` | Tool allowlist for the subagent. |

### roles.toml

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[role]]`.name | string | **required** | Role name. Unique. |
| `[[role]]`.kind | enum | **required** | `scan`, `decide`, `work`, `review`, `check`, `integrate`, `supervise` or `human`. Any other value is an error. |
| `[[role]]`.agents | array of strings | `[]` | Agents that may fill the role: declared agent names, `pairing:<p>` or `lane:<l>`. |
| `[[role]]`.select | enum | `ladder` | How an agent is chosen: `ladder`, `round-robin`, `cheapest-available` (the first agent whose account admits a start now, else the first; D-177) or `expr`. |
| `[[role]]`.select_expr | expression | `""` | Required when `select = "expr"`. |
| `[[role]]`.prompt | string or array | `[]` | Prompt template files. |
| `[[role]]`.prompt_by_adapter | table of string or array | `{}` | Prompt files added after the role's prompt when the session's adapter kind is the key, for example `claude = ["prompts/qwen-claude-trailer.md"]` (D-61). Rendered the same way. A session whose adapter is not listed gets nothing added, so a role without the key is unchanged. Applies to a `builtin:fix` brief (the adapter is its runner's) and to a generic role's session. Checked by `kads config check`. |
| `[[role]]`.variant | string | `""` | Expression that picks one prompt variant per unit. |
| `[[role]]`.input | expression | `""` | Which units or artefacts the role consumes. |
| `[[role]]`.output | path | `""` | JSON Schema for the role's result, relative to the config directory. |
| `[[role]]`.output_to | string | `unit` | `unit`, or the name of a channel that receives child units. |
| `[[role]]`.outcomes | array of strings | kind default | Outcome strings the role may report. Empty means the kind's defaults: `work` and `integrate` give `pass`, `fail`, `escalate`, `hold`; `review` gives `accept`, `rework`, `reject`, `escalate`; `scan` gives `done`, `empty`; `decide` and `supervise` give `done`; `check` gives `pass`, `fail`; `human` gives `resolved`. |
| `[[role]]`.timeout | duration | `45m` | Time limit for one run. |
| `[[role]]`.on_invalid | enum | `retry-once` | When output fails its schema: `retry-once`, `fail` or `hold`. |
| `[[role]]`.fallback | string | `""` | Deterministic result when output stays invalid, for example `keep` or `route:<x>`. |
| `[[role]]`.engine | string | `generic` | Executor: `generic`, `builtin:<name>`, `internal:<name>` or `command`. A `human` role takes `""`; a `check` role takes `internal:<name>` or `command`. |
| `[[role]]`.checks | array of strings | `[]` | Checks the engine runs on a `work` or `integrate` result after its session. Names: `internal:submit_check`, `internal:negctl`. Any other name is a validation error. |
| `[[role]]`.evidence | bool | `true` | A `review` rejection or rework must cite founded evidence (`file:line` or an exit code, per `policy.review.evidence_regex`). `false` accepts blocking entries without it. |
| `[[role]]`.command | array of strings | `[]` | argv, for `engine = "command"`. |
| `[[role]]`.needs.account | string | unset | Account the role's runs use. |
| `[[role]]`.needs.ram_gb | f64 | unset | RAM the role's runs need, in GB. |
| `[[role]]`.two_stage | string | `""` | Two-stage selector for the built-in review. |
| `[[role]]`.export | string | `""` | Export file name for the classic exporter. Empty means none. |
| `[[role]]`.max_rounds | u32 | unset | Rounds allowed before the step gives up. At least 1. |
| `[[role]]`.note | string | `""` | Free text for people. |
| `[[role]]`.supervise | table | unset | Long-lived session policy. Valid only on a role of kind `supervise` (`[role.supervise]`, DESIGN-ROLES §3, D-47). When set, the role's outcomes default to `done` and `continue`. |
| `[role.supervise]`.heartbeat | duration | `"10m"` | Silence allowed before the adapter watchdog stops a session (its `quiet_s`). A stopped session is replaced. Must parse. Note: the watchdog counts the session's output, not `kads_progress` notes. D-158: it replaces the provider's `quiet_s` for the session (before, the provider's value silently won); a session waiting on a delegate or on a long MCP call prints nothing, so it must exceed `timeout_s + 180` of every delegate of the lane. |
| `[role.supervise]`.max_session_tokens | u64 | `254000` | Compaction budget. A session whose peak context exceeds it, with no answer, is replaced; a session answering `continue` is replaced whatever its tokens. Must be at least 1. |
| `[role.supervise]`.max_restarts_per_day | u32 | `5` | Restarts (new sessions after a `continue`, a compaction or a missed heartbeat) allowed per role per UTC day. The next one holds the unit with `supervisor ceiling reached: restarts ...` and sends one `ceiling` notice. `0` = no cap (D-179). Separately, the 3rd restart in a row within one step run whose session made no successful train action holds the unit (`supervisor made no progress: ...`). |
| `[role.supervise]`.cost_ceiling_usd_per_day | f64 | `20.0` | Spend allowed per role per UTC day: the cost of its child sessions. Beyond it, the next session holds the unit with `supervisor ceiling reached: spend ...`. Must not be negative. |
| `[role.supervise]`.max_sessions | u32 | `1` | Concurrent sessions of the role. Enforced by the serving lane's `max_open`; a lane whose `max_open` is larger draws a warning. Must be at least 1. |

### pipeline.toml

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[pipeline]`.name | string | **required** | Pipeline name. Recorded with each run. |
| `[pipeline]`.version | u32 | `1` | Pipeline version, recorded with each run. |
| `[pipeline]`.entry | array of strings | `[]` | Steps a new unit may start at. Each must be a declared step. |
| `[[trigger]]`.on | string | **required** | `manual`, `schedule:<spec>`, `event:<name>` or `git:<pattern>`. |
| `[[trigger]]`.submit | table | `{}` | Fields for the unit the trigger creates. Copied as TOML values. |
| `[[trigger]]`.step | string | unset | The step a unit created by this trigger enters. Must be a declared `[[step]]` and listed in `[pipeline].entry` (validation names the trigger and the step). Unset means `entry[0]`. Read by `kads submit` (`kads-job/src/pipeline.rs`, `submit`). |
| `[[step]]`.name | string | **required** | Step name. Unique. |
| `[[step]]`.role | string | **required** | A `[[role]]` name. |
| `[[step]]`.lane | string | unset | Pins the step to one lane. Empty means any lane that serves the role. |
| `[[step]]`.when | expression | `""` | Gate, evaluated when a unit enters the step. Empty means always run. A false gate takes `else`. |
| `[[step]]`.else | string | `""` | Target taken when `when` is false. |
| `[[step]]`.next | table | `{}` | Outcome to target. A target is a step, `complete`, `drop`, `fail` or `hold:<reason>`. Reserved keys `exhausted`, `diagnose`, `children-done` and `*` are described in the Checks list above. |
| `[[step]]`.max_rounds | u32 | unset | Rounds allowed for a loop through this step. At least 1. |
| `[[step]]`.prompt_extra | string | `""` | Text appended to the prompt for this step. |
| `[[step]]`.join | string | `""` | `all-children` for fan-in. Empty means none. |
| `[[step]]`.budget | table | `{}` | `usd` (f64) and `sessions` (u32) caps for the step. |
| `[status_map]` | table | `{}` | `UnitStatus` string to `"step:state"`. See the section introduction. |

### sandboxes.toml

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[[sandbox]]`.name | string | **required** | Sandbox name. Unique. |
| `[[sandbox]]`.backend | enum | `none` | `bwrap`, `landlock`, `haiku-exec` or `none`. |
| `[[sandbox]]`.worktree | table | `{mode = "fresh", from = "unit-base"}` | Worktree for each run. |
| `[[sandbox]]`.worktree.mode | enum | `fresh` | `fresh`, `reuse`, `detached` or `none`. |
| `[[sandbox]]`.worktree.from | enum | `unit-base` | `unit-base`, `integration-tip` or `fix-base`. |
| `[[sandbox]]`.worktree.branch | string | `""` | Branch name pattern. |
| `[[sandbox]]`.worktree.readonly | bool | `false` | Read-only worktree. |
| `[[sandbox]]`.fs.read | array of strings | `[]` | Paths readable inside the sandbox. Empty: the whole filesystem is readable. Set: the root is empty and only `/usr /bin /lib /lib64 /etc /opt` and these paths are visible (bwrap). A symlink (a launcher in `~/.local/bin`) is followed: its target is bound and the link recreated. A path that does not exist is skipped with a note. |
| `[[sandbox]]`.fs.write | array of strings | `[]` | Paths writable inside the sandbox. `{account}` mounts the session's own account directory read-write (a CLI's login and token refresh); without it that directory is mounted read-only. |
| `[[sandbox]]`.net | string | `deny` | `deny`, `loopback`, `allow` or `allowlist:[...]`. |
| `[[sandbox]]`.env.allow | array of strings | `[]` | Environment variables passed through. |
| `[[sandbox]]`.env.from_account | bool | `true` | Mount the account's credential directory read-only. |
| `[[sandbox]]`.limits.cpu_s | u64 | unset | CPU seconds. |
| `[[sandbox]]`.limits.mem_gb | f64 | unset | Memory, in GB. |
| `[[sandbox]]`.limits.procs | u32 | unset | Process count. |
| `[[sandbox]]`.limits.disk_gb | f64 | unset | Disk, in GB. |
| `[[sandbox]]`.limits.wall | duration | unset | Wall-clock limit, for example `90m`. Enforced for a provider's jail (`[[provider]].sandbox`): a session past it is stopped and ends `Stalled` (not an attempt; the model rests). The other limits are parsed only. |
| `[[sandbox]]`.note | string | `""` | Free text for people. |

---

## Prompt templates

Design: `spec/DESIGN-ROLES.md` §6, decision D-31. Prompt paths (`prompt = ...` in agents.toml,
roles.toml and subagents) are relative to the config directory. Each file is a minijinja template.

- **Composition.** A session prompt is the agent's `prompt` files (agents.toml), then one of the
  role's `prompt` files, then the step's `prompt_extra` (pipeline.toml). Each part is rendered and
  the parts are joined with a blank line. This is the text a session receives.
- **Variants.** A role may list several prompt files. `variant = ""` (the default) picks the first.
  `variant = "hash(unit.id)"` picks the file at `fnv1a(unit.id) % count`, so a unit always gets the
  same prompt. The chosen file is recorded in the rendered prompt as `variant`.
- **Hot reload.** Files are read on every render. An edit applies to the next session with no
  restart, and the rendered text's sha256 changes with it.
- **Context.** Every key is always present:

  | Variable | Meaning |
  |---|---|
  | `unit` | The unit: `id`, `kind`, `title`, `status`, `round`, `priority`, `data`, ... |
  | `repo` | The `[repo]` section of repo.toml. |
  | `role` | The role. |
  | `agent` | The agent that runs the session, with `pairing:`/`lane:` expanded. |
  | `step` | The pipeline step the session runs for. |
  | `lane` | The lane the unit runs on. |
  | `round` | The unit's rework round. |
  | `prior.<role>` | The latest output of that role (`outcome`, plus its fields). |
  | `channel.<name>` | The list of records written to channel `<name>`. |
  | `rules` | The text of the rule files listed in repo.toml `[rules] files`. |
  | `schema` | The role's output schema, pretty-printed JSON, or empty. |
  | `tools` | The tool documentation, one tool per line. |
  | `vars` | The `[prompt_vars]` table of repo.toml (strings), with `report_dir` from `[report].dir` (D-55). Always present. |
  | `brief` | The values a `builtin:fix` or `builtin:review` brief is built from (empty `{}` for other roles). The keys are the placeholders of the built-in template: `unit_id`, `title`, `kind`, `text`, `acceptance`, `notes`, `rules`, `report_path`, `verdict_words`, `branch`, `base`, `product` for fix; `focus`, `range`, `diffstat`, `verdicts`, `categories`, `evidence_rule`, `small_fix`, `negctl`, `previous_reviews`, `unfounded`, `output_format` and the shared ones for review (D-55). |
  | `duet` | The values of one duet turn (D-61), set by the duet runner for the prompts of `duet_prompts` only: `brief`, `max` (the plan's packet limit), `packet`, `packet_id`, `worktree`, `handoff`, `worker_status`, `worker_stopped`, `commits`, `diff_stat`, `dirty`, `diff`, `queue`, `reason`, `plan`, `notes`, `git_log`, `git_status`, `history` (a list), and the flags `lead_resumed`, `lead_stopped`, `lead_readonly`, each present only when it holds. Empty `{}` everywhere else. |

- **Includes (D-55).** `{% include "prompts/x.md" %}` renders another file with the same context. The
  path is relative to the config directory. An absolute path, or any path containing `..`, is refused
  and the error names the path. A missing file is the usual template-not-found error.
- **Built-in engines (D-55).** A role with `engine = "builtin:fix"` or `"builtin:review"` that declares
  `prompt` gets its brief from those files, rendered with this context and `brief`. The unit's `data`
  also carries `worktree`, `logs`, `branch`, `base` (fix) and `worktree`, `branch`, `base`, `head_after`,
  `diff_stat`, `small_fix` (review). Without `prompt` the built-in placeholder template is used, unchanged.
  A review prompt that does not render `brief.output_format` gets the answer format appended.
- **Adapter prompts (D-61).** A `builtin:fix` role's `prompt_by_adapter` files for the session's adapter are
  appended to its brief, after its own prompt; the brief's `unit.data` also carries `model`. A generic role's
  session gets the same files, in the same way.
- **Duet prompts (D-61).** A duet runner renders the files of its agent's `duet_prompts` with `duet` set to
  the turn's values and `vars.max_packets_per_plan` and `vars.worker_max_requests` set to the duet's limits.
  `fix-template.md` in a run folder lists the prompt files a role prompt was composed from (D-61).
  A duet of a pairing with `duet_prompts` (D-65) renders the pairing's files, so every lane whose
  `runner.pairing` names it runs them. The agent's own table, when it names one, is used instead.
- **Strict undefined.** Any name outside the context is an error, not a blank. Under minijinja 2.24
  strict mode this includes `{{ nonexistent }}`, a missing key of an existing map such as
  `{{ unit.nope }}`, a truth test of a missing key (`{% if unit.nope %}`) and iterating an undefined
  value. Guard an optional field with `{% if unit.nope is defined %}`. Free-form data (`unit.data`,
  channel records) is not in the schema, so guard those fields too. The error names the variable and
  the file.
- **Config check.** `kads config check` renders every prompt a role, agent or subagent names, and
  each step's `prompt_extra`, against a synthetic context for each role that uses it. Syntax errors
  and unknown variables are reported in the file that names the prompt, for example
  ``roles.toml: template error in prompts/fix.md: line 3: undefined variable `unit.nope` ``.
  Synthetic channel records carry the keys of the producing role's output schema.

---

## Appendix: keys with no runtime reader

These keys are parsed and validated but no code outside `crates/kads-core/src/config` reads them.
They were found by searching `crates/` for each field name on 2026-11-16. A search can miss a read
made through an unusual path, so confirm before relying on one.

- `[repo]`: `upstream_base`; `[commands]`: `configure`, `lint`, `test`; `[rules]`:
  `checklist_section`; `[product]`: `language`, `realtime_rule`; `[paths]`: `legacy_dir`
- Roles model (R1): every key of `agents.toml`, `roles.toml`, `pipeline.toml` and `sandboxes.toml`, and
  `[[lane]]`.roles, is parsed and validated. Dispatch does not read them yet (R2 onward).
- `[train]`: `cohort_max_wait_h`
- `[[model]]`: `shared_channel`, `paid`
- `[defaults]` (quotas): `poll_s`, `max_age_s`; `[reserve]`: `enabled`, `cutoff_pct`, `horizon_h`
- `[profile.<name>]`: `provider_route`, `lean`
- `[[tier]]`: `below` (the score-to-tier step is not in this workspace); `[ladder]`: `doctor`
- `[review]`: `platform_note`; `[ci]`: `trigger_pattern`
- `[[stage]]`: `needs.gpu`
- `[[job]]`: `jitter_s`
- `[build_pool]`: `nice` (parsed and bounded to 0 to 19; KADS does not wrap sessions in `nice`)
- `[reliability]`: `external_usage_pct`, `session_lost_after` (both read by the self-recovery sweep and usage check, D-46)

`kads doctor` lists the keys above that the live config sets away from their default, in one
`info` finding (rule `unread-keys`). Keys that code reads are not in this appendix. Keys that were
here and are now read: `[[provider]].long_notice_h`, `[[model]].slots`, `[[model]].slots_by_kind`,
`[review].two_stage_features`, `[notify].min_severity`. `[[lane]].note` is documentation only, so
it is not listed here either (see its row in the lanes table).


## flows.toml: `[flow] drive` and bindings (D-97)

`flows.toml` (optional) is proved at config load (D-86, `spec/FLOWS.md`). With `drive` the supervisor
also runs from it.

| Key | Where | Meaning |
| --- | --- | --- |
| `drive` | `[flow]` | `off` (default), `shadow` or `on`. |
| `bind` | `[[process]]` | `unit`, `train` or `sweep`: the real kind of thing an instance stands for. A train and a sweep have one instance. |
| `filter` | `[[process]]`, `bind = "unit"` | An expression over `unit.*` choosing which real units are instances. Empty: every unit. |
| `[process.map]` | `[[process]]` | Flow state -> the real positions it stands for: `<step>:<state>` (`fix:running`), `hold:<reason>`, `complete`, `drop`, `fail`; `*` matches any run of characters (`hold:*`, `review:*`); a list for several; `[]` for a state only the model has. The first state in `states` order that matches wins. For a train: `idle`, `building`. For a sweep: `none` (also `error`), `running`, `complete`, `failed`. |
| `[process.counters]` | `[[process]]` | Flow counter -> real counter: `rounds:<step>` (rounds entered at a step, `data.step_rounds`), `round`, `escalation`, `data:<key>`; for the train `failures` (the run of failed trains). |
| `bind` | `[[var]]` | `running.work` (sessions counting against `max_concurrent`), `running.reviews`, `running.all`, `running.<role>`, `cap.work` (`max_concurrent`), `cap.reviews` (`max_reviews`), `trains.building`, `sweeps.running`. |
| `action` | `[[rule]]` | The supervisor action the rule gates: `dispatch`, `dispatch:<step>`, `review-start`, `train-start`, `train-promote`, `sweep-start`. |

When `drive` is not `off`, every state, counter and variable must be bound, and a guard (`when` of a rule
with `action` or `on`) may read only bound things: `count.<process>.<state>`, `self.<counter>`, a bound
variable or a train/sweep `state`/counter; a numbered instance (`unit.1.state`) is refused. A binding that
does not resolve makes the config refuse to load. `pipeline.toml` keeps which role runs at which step;
with `drive = "on"` its `next` routes must agree with the flow (a disagreement is a config error naming
both). Example: `instances/zene/flows.toml`, `examples/flows/minimal-bound.toml (the minimal pipeline: copy it to the instance as flows.toml)`.
