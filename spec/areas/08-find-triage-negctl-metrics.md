# 08 - Finder, triage/classifier, negative control, metrics

Scope: as-built behaviour of the Python implementation under `~/.local/share/zene-bunny-fix/`, read read-only on 2026-11-16.
Paths below are shortened: `RT/` = `/home/kruzzzzy/.local/share/zene-bunny-fix/`, `PROG/` = `/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/`.
Line numbers are from the files as they stand today. "unverified" marks anything I did not confirm by reading the code path.

Files read: `RT/patrol/patrol.py` (identical logic to `PROG/tools/luna-patrol/patrol.py`, which is what actually runs; the diff is two import lines moved, line numbers unchanged), `RT/qwen/patrol-run.sh`, `RT/patrol/prompt.txt`, `RT/patrol/triage_new.py` (sections: 1-200, 193-362, 363-478, 479-629, 685-838, 913-970, 1036-1069; it is identical to `PROG/tools/luna-patrol/triage_new.py`), `RT/patrol/clef_client.py`, `RT/patrol/classify.py` (41-105), `RT/patrol/dedup.py` (constants), `RT/patrol/difficulty.py` (27-32), `RT/patrol/difficulty_v2.py` (head), `RT/patrol/bug_difficulty_sort.py` (head, 111-120), `RT/patrol/root_causes.py` (constants and defs), `RT/patrol/retriage_open.py` and `retriage_v2.py` (heads), `RT/patrol/stopping.py` (docstring), `RT/qwen/negctl.py` (full), `RT/qwen/benchmark.py` (headers, summarise, grep), `RT/qwen/digest.py` (main), `RT/docs/BLUEPRINT.md` sections 4, 5, 8.2, 16.

Not read in full (only grep or partial): `classify.source_context`, `triage_new.publish` (839-868), `triage_new.dry_run`, `difficulty_v2.py` body, `root_causes.py` candidate/confirm bodies, `bug_difficulty_sort.py` main, `retriage_v2.py` body, `benchmark.py` markdown/attempt-collection bodies, `digest.py` weekly scorecard body.

---

## 1. Finder (patrol)

### 1.1 Entry points and holds
- Runner: `RT/qwen/patrol-run.sh`. Executed as a user service (the unit name `zene-patrol` is used by `digest.py`; the unit file itself was not located, unverified).
- Order of gates in the script:
  1. `RT/qwen/PATROL-DISABLED` exists: exit 0 (line 3-6). Owner-permanent off switch.
  2. `RT/qwen/PATROL-ENGINE` reads `beam`: remove `STOP`, `exec` the patrol on Beam. This branch is **before** the hold and the usage check (lines 14-17), so neither `PATROL-HOLD` nor the 50 % Luna ceiling applies to Beam. See pitfall P1.
  3. `RT/qwen/PATROL-HOLD` exists: print its text and exit 0 (line 18). Owner 2026-10-20: while held, Luna reviews and fixes and does not find. The hold file is Luna-only by its own comment (lines 10-12).
  4. Luna weekly usage from `RT/qwen/USAGE.json` (`luna_weekly_used`) at or above 50: stay stopped (lines 19-20). The header comment says `usage_monitor` writes the STOP file; the script does not check for that file.
  5. Otherwise remove `research/reviews/luna-patrol/STOP` and exec `tools/luna-patrol/patrol.py --repo zene-cachyos --branch "$(cat RT/qwen/FIX-BASE)" --workers 3` (lines 21-22).
- Working directory is `PROG/` (line 9), so the relative `tools/luna-patrol/` path and the relative `research/reviews/luna-patrol` output are resolved from there.

### 1.2 Inputs
- Repository: `--repo` (default `HERE/../../zene-survey`, patrol.py:285; that directory does not exist, so the runner's `--repo zene-cachyos` is always needed).
- Revision: `--branch`, default `HEAD`, set by the runner from `qwen/FIX-BASE` (patrol.py:286; run script line 16/22). The patrol reads the git tip with `git rev-parse` (patrol.py:257), never a working tree.
- Upstream base: constant `UPSTREAM_BASE = "4e677cb6c6ab"` (patrol.py:29), used for inherited-file diffs.
- File sets: `tests/fork-sources.txt` (fork-written files) and `tests/upstream-modifications.txt` (inherited files changed by the fork), both read from the git tree (patrol.py:100-101). Everything else under `ls-tree` is optional "upstream" (whole file) or "vendored" (only with `--with-vendored`) (patrol.py:68-82).
- Skipped: prefixes `tests/ data/ cmake/ tools/ doc/ docs/ buildtools/` (line 61), vendored paths (lines 62-64), code files over 300 000 bytes (line 65, 76-77), submodules (size `-`).
- Prompt: `RT/patrol/prompt.txt` (25 lines) with `{ANGLE}` replaced per pass. It forbids tool use ("Do not run any commands"), lists the known-by-design exceptions (must stay in sync with AGENTS.md "Verified facts"), and requires a fixed text block per bug (`BUG n:`, where, what, when, fix, difficulty, confidence) and a final `TOTAL: n bugs` line.

### 1.3 Per-pass algorithm (`one_pass`, patrol.py:256-280)
1. `rev = git rev-parse <branch>`; `angle = ANGLES[pass_no % 6]` (ANGLES at lines 31-43: general, threads, undo, lifetime, edges, ui).
2. `slices_for(...)` (lines 99-121): fork files then inherited then upstream, sorted by basename (lower-cased) with `.cpp` after headers; the list is rotated by `(pass_no * 37) % N` so boundaries move every pass; files are packed greedily into slices of `slice_kb * 1024` bytes (default 230 KB). Fork files are numbered whole (`FILE`), inherited files as `-U30` diffs against `UPSTREAM_BASE` (`DIFF`), upstream whole (`UPSTREAM FILE`), vendored (`VENDORED FILE`) (lines 85-96).
3. Output folder `pass-NNNN-<rev9>-<angle>/` under the out dir (line 260). `STATUS.md` line "pass N started: ... at <rev9>, angle '<a>', K slices, engine <e>" (line 262).
4. Each slice runs in a `ThreadPoolExecutor(args.workers)` (default 3). Before each slice the `STOP` file is checked (line 267); a slice that is not started after STOP returns 0 silently.
5. Engine call with 4 attempts (`run_codex`, lines 191-204): `patrol_engine()` decides:
   - `beam`: `opencode run --pure --model opencode-go/beam-free --variant max --format json --dir ~/.cache/zene-tmp/patrol-beam` with the prompt and the slice on stdin; JSON `text` parts are joined into `slice-NNN.md` (lines 166-188).
   - `luna` (default): `codex exec -m gpt-6-luna -c model_reasoning_effort="max" -s read-only --ephemeral -o slice-NNN.md` (lines 197-199). Not a haiku path: `light_engine()` always returns `"luna"` (lines 135-139), so `light_cmd` never selects `haiku-exec` for the patrol.
   - Failed attempts sleep 300 x (attempt+1) s (lines 187, 203), so one dead slice costs up to about 50 minutes before it is skipped.
6. `record()` (lines 226-235): parse blocks (`findings_of`, lines 207-218, split on `BUG n:`; `where` regex accepts `.cpp|.h|.c|.hpp` only), compute `key_of` (line 221-223), set `duplicate` when the key was seen, and append every finding (duplicates included) to `findings.jsonl`.
7. Pass end: `STATUS.md` "pass N finished: K new findings" (line 280). A skipped slice is only a status line "slice i: <engine> failed 4 times, skipped" (line 271) and the pass still reports "finished" (see P2).
8. Loop: `main()` (lines 283-303) runs passes until `STOP` exists or `--passes` is reached. `patrol.pid` is written at start (line 295); `STATUS.md` gets "stopped" at the end.

### 1.4 Stop conditions
- `STOP` file in the out dir (checked at slice start and at the pass loop).
- `--passes N` (default 0 = until STOP).
- Runner gates above (PATROL-DISABLED, PATROL-HOLD, Luna weekly >= 50 %). Beam bypasses the last two (P1).
- The finder has no statistical stop of its own. `RT/patrol/stopping.py` implements an owner rule (2026-10-09) for sweep-to-fix rounds: incidence Good-Turing and Chao2 bounds on "new major" clusters over T >= 2 passes, decided at confidence 0.75 against threshold 0.25, and a round with no repeat-free majors stops after 5 passes (stopping.py:1-20, `garwood_upper` 35, `round_stats` 55, `main` 126). Which live runner calls it is unverified.

### 1.5 Output record schema (`findings.jsonl`, one JSON object per line)
`title`, `file` (basename-resolved path from `where:`, "" if missing), `line` (int, 0 if missing), `confidence` (high/medium/low or ""), `difficulty` (easy/hard/unsure or ""), `text` (the full block), plus metadata from `record`: `pass`, `rev` (9 chars), `angle`, `slice`, `engine` (luna/beam), `duplicate` (bool), `key`.
Other finder outputs: `pass-NNNN-.../slice-NNN.md` (raw model reply), `slice-NNN.log` (process log), `STATUS.md` (line-oriented; parsed by triage, see 2.1), `patrol.pid`, `STOP`.
Location: `PROG/research/reviews/luna-patrol/` (the runner's relative `--out` default; the script's own `--out` default resolves elsewhere, see P5).

### 1.6 Engines available
- Luna (`codex exec`, gpt-6-luna, max effort, read-only): default.
- Beam (`opencode run`, `opencode-go/beam-free`, variant max): selected by `qwen/PATROL-ENGINE` = `beam`, read per slice. The owner moved finding to Beam on 2026-10-24 (per the patrol.py comment, 151-153).
- Haiku: not reachable from the patrol (see 1.3 step 5). The code path exists in `light_cmd` but `light_engine()` is hard-wired to Luna.

---

## 2. Triage: dedup, realness, difficulty, root causes, retriage

### 2.1 Driver and inputs
- Service: `RT/systemd/zene-triage.service:12` runs `RT/clef-venv/bin/python tools/luna-patrol/triage_new.py --watch` (relative path; the unit's WorkingDirectory was not checked, unverified).
- Modes (`main`, triage_new.py:1036-1069): `--once`, `--watch` (poll every `--interval`, default 600 s; exits when `STOP` exists, no pass is incomplete, and nothing is pending), `--dry-run` (no Clef, no GPU; `dry_run` at line 979). Default `--repo` is `PROG/zene-ui` (Config, line 154-168), not `zene-cachyos`; the unit passes no `--repo` (see P6).
- Pass completion (`pass_states`, lines 176-216): parses `STATUS.md` with regexes `STARTED`/`FINISHED` (lines ~ 'STARTED = re.compile' near 46-50 of the module header). States: `finished`, `superseded` (a later pass started), `abandoned` (patrol process dead, via `proc_alive` on `patrol.pid`), `running`. Only complete passes are triaged.
- Frozen snapshot check (`load_findings`, lines 414-424): `findings.jsonl` must begin byte-for-byte with `PROG/research/reviews/luna-clef-2026-10-05/findings-snapshot.jsonl`, else the run refuses. A trailing partial line is ignored.
- Ledger (`load_ledger`, lines 536-557): rebuilt from `decisions.jsonl`; only rows whose `(pass, run_id)` has a `pass_complete` marker count. Run lock: `flock` on `<out>/.lock` (run_once, line 913-).

### 2.2 Dedup into clusters (`triage_pass`, lines 696-838; method per `dedup.py`)
- Candidates: new rows of this pass (`pass` field = pass number, index >= frozen snapshot length) that the patrol did not flag `duplicate` (`plan_pass`, lines 685-694).
- Known clusters (`known_clusters`, 479-534), in order:
  (a) frozen 10-05 dedup clusters (`research/reviews/luna-dedup-2026-10-05/run-v2/clusters.jsonl`);
  (b) 10-06 inventory including `review-*` items (`luna-easy-fix-2026-10-06/inventory/*.jsonl`);
  (c) clusters this tool made in earlier passes, plus joins;
  (d) bugs in the Qwen fixer's hands: `RT/qwen/state/*.json`, with the finding JSON read from the last `runs/<slug>.r<n>/brief.md` (`brief_finding`, lines 447-456).
- Embeddings: `nomic-embed-text` via `dedup.embed_all`, cached in `<out>/embeddings.npz`, seeded by a copy of the frozen 10-05 vectors (`OllamaModels.embed`, lines 363-397). Embedding text = title + what + when + fix (`dedup.embed_text`).
- Thresholds `dedup.DEFAULTS = {lo: 0.84, hi: 0.94, t: 0.40}` (dedup.py:29). Compare only same-file pairs (`sim`, `link`, lines 582-629).
- Band rule: cos >= HI is similarity 1; cos < LO or different file is 0; in between the Clef same-defect probability is used (`SAME_QUESTION`, `noul`; `band_pairs` 569-580). Each Clef band judgement is journaled in `<out>/pair-judgements.jsonl` keyed by `(a, b, sha(text_a + text_b))`, with the model digest. A band pair without a judgement scores 0.0 (`band_default`, line 582).
- Joining: average linkage with cluster held fixed: a new finding joins the cluster with the highest mean similarity if that mean >= 1 - T (0.60). A cluster containing a finding of the same pass is never joined. Greedy heap with version counters (lines 606-628).
- Remaining new findings get `new-p<pass>-<n>` ids (`new_cluster_ids`, 558-566), refused if they collide or start with `review-`.
- Patrol's own `duplicate` flag (exact key match, see P3) is a second path that drops without embedding: `decisions` rows with `reason: "repeat"` and `join_via: "patrol duplicate flag ..."` (lines 811-820).
- Measured accuracy stated in BLUEPRINT section 5.1 (pairwise P 0.988, R 0.992 on a 516-pair gold set) is not re-measured here (unverified for the current data).

### 2.3 Realness ("is it real?", `classify.py`)
- Questions (`classify.QUESTIONS`, lines 41-55): `real` (score 1-5), `still_present` (noul), `false_positive` (noul), `already_fixed` (noul). `CONTRACTS` text at line 22 lists the intended behaviour that Clef must respect.
- Context sent (`triage_pass`, lines ~ 760-772): the original code at the pass revision (`original_code`, or "IDENTICAL to current code"), the current code at the pass's `revision` (HEAD of the base at triage time), the finding with Luna's difficulty line stripped (`clef_text`, line 148), prior review evidence (TF-IDF top 2 with cosine >= 0.20 over `reviews/catchup-2026-10-04/fix-reports`; chunks capped at 4500 chars; `REVIEW_TOP, REVIEW_MIN, REVIEW_CHUNK = 2, 0.20, 4500`).
- Disposition (`classify.disposition`, lines 56-72): `likely_false_positive` if false_positive >= 0.75 and real <= 1.5; `already_fixed` if already_fixed >= 0.75 and still_present <= 0.25 and real >= 2; `likely_open_bug` if still_present >= 0.75 and real >= 3 and false_positive <= 0.25; otherwise `needs_context`. Only `likely_open_bug` and `needs_context` continue to difficulty (`OPEN_REALNESS`).
- Cache: `realness.jsonl` keyed by `(finding_id, sha of the context)`; a changed context gives a new call.
- Drop rule: any other disposition writes a `dropped` decision with `reason` equal to the disposition.

### 2.4 Difficulty, method 1 (per-bug v2 questions)
- `difficulty_v2.QUESTIONS` (lines 8-10): `easy`, `hard`, `context` (all noul, conditional on the finding being real). The scope string `DIFFICULTY_SCOPE` (triage_new.py ~ line 42-47) must match `difficulty_v2.py` (test_triage_new checks this).
- `difficulty.label` (difficulty.py:27-32): `easy` if easy >= 0.85, hard <= 0.25, context >= 0.75; `hard` if hard >= 0.75; else `needs_context`. Unresolved path gives `needs_context`.
- Stored in `difficulty.jsonl`; `context_required` is `context < 0.75`.
- Blueprint section 5.3 says this labelled about 92 % of the queue `needs_context`. Not re-measured.

### 2.5 Difficulty, method 2 (pairwise ranking, `bug_difficulty_sort.py`)
- Question (line 39): "which of these two bug reports is harder to fix correctly" (choice-type answer, presented as `harder`).
- `harder(a, b)` (lines 111-120): **one** Clef call per pair, with the presentation order chosen by the parity of `sha256("a|b")`. The docstring says "averaged over both presentation orders" and the blueprint (5.3) says "in both orders", but the code asks once (see P8).
- Sort: merge sort over the whole queue (`merge_sort`, line 132), later additions placed by binary insertion (`insert`, line 146; about 12 calls each).
- Output: `RT/qwen/BUG-RANK.json` with `pct = rank / (n - 1)` (0 = easiest) (main, line 157-190). `RT/qwen/BUG-RANK-DIRECT.json` and `bug_difficulty_direct.py` are the direct-scoring variant (not read).
- All Clef calls run inside a `GpuLease` (see 2.8).

### 2.6 Still open on today's code (retriage)
- `retriage_open.py` (105 lines; older): asks the realness questions with "current code" = base now; appends one row per (cluster, revision) to `RT/qwen/CLEF-RETRIAGE.jsonl` (lines 12-13, 35). `qwenfix.load_queue` drops a cluster whose latest row is `already_fixed` or `likely_false_positive` (comment in its header and `qwenfix.py:452-460`).
- `retriage_v2.py` (156 lines; newer): states that `real` is too conservative (median 2.85) and that `still_present` carries the signal; it turns `still_present` into an ordering and skip signal. Thresholds `LIKELY_FIXED_AT = 0.25`, `STALE_AT = 0.50` (lines 38-39); output `research/reviews/retriage-v2/rows.jsonl` and `RT/qwen/CLEF-OPEN-SCORE.json`.
- Which of the two is wired into the fixer queue today is unverified. `qwenfix.py` still names `retriage_open.py` in a comment (line 453).

### 2.7 Shared root causes (`root_causes.py`)
- Paths: `PROG/research/reviews/root-causes/`, code tree `PROG/zene-cachyos` (line 41), embedding endpoint `http://127.0.0.1:11434/api/embed` (line 42).
- Constants (lines 58-63): `SIM_LINK = 0.80` (text link across files), `SIM_PATTERN = 0.72` (when both bugs match one pattern class), `MAX_IDENT_SPREAD = 25` (an identifier named by more bugs is too generic), `MAX_FAMILY = 25`, `CUT = 0.18` (average-linkage distance for families of 3-25), `JUDGE_THRESHOLD = 0.25` (mean of plain and code-context judgements).
- Signals (lines 47-56 `PATTERNS`, `IDENT` regex at 43): enclosing-function identifiers and rare callees from code, text embedding similarity, and keyword pattern classes. Pattern only strengthens a text link.
- Output: confirmed families to `RT/qwen/ROOT-CAUSE-GROUPS.json`; `qwenfix` runs one job per family of at most 6 (`ROOT_CAUSE_MAX = 6`, qwenfix.py:477).

### 2.8 Clef (the local classifier) and its I/O
- Model: `clef-flash` served by Ollama on `127.0.0.1:11434`, custom endpoint `/v1/systemone` (`clef_client.py:20-21`; `classify.post` line 74 posts to `host + /v1/systemone`). Embeddings: `nomic-embed-text` on the same Ollama.
- Request body: `{"model": "clef-flash", "state": {...}, "questions": {key: {type, instructions, criteria?}}}`. Reply: `{"answers": {key: ...}}` where `noul` is a probability, `score` is an index into `criteria` (1-5 for realness), `choice` is per-criterion probabilities.
- Two clients exist: `classify.post` (3 attempts, 2 s / 4 s back-off, raises on missing answer keys, `triage_new` uses this) and `clef_client.post` (4 attempts, 3 s x n back-off, optional append-only answer cache `Cache`, `post_fn` for tests; not used by triage_new, used by other tools; measured ~185 calls/min, clef_client.py:6-9).
- Every journal row stores `model` and `model_digest` from `/api/tags` (`OllamaModels.pins`, lines 363-380). A changed digest gives a refused run before the GPU request (run_once).
- Model errors never become verdicts: missing key or HTTP error raises, and the pass is not marked complete.

### 2.9 GPU request/free handshake (triage side, `GpuLease`, triage_new.py:277-356)
- Files, all in `RT/qwen/`: `GPU-REQUEST` (content `<pid> <iso-time> triage_new.py`), `GPU-FREE` (written by the fixer when it yields; `qwenfix.py:424-440`, `yield_gpu_if_requested`), `fix.pid` (fixer liveness, needle `qwenfix`), `QWEN-GPU-RELEASED` (a marker from `restart_without_backlog.py:61`, not part of the protocol as read).
- `acquire`: wait while a foreign `GPU-REQUEST` names a live PID; write our request; then wait until `GPU-FREE` has an mtime >= request time - 1 s, or until `fix.pid` names no live qwenfix. If no fixer is alive and Strata (port 8081, `strata_pids` via `ss`) is still running, stop it (`stop_strata`, SIGTERM to the listener's process group). Then `_wait_vram(11000 MiB, 300 s)` via `nvidia-smi`, and proceed even if VRAM is not free.
- `release` (also atexit and SIGTERM through `on_signal`): unload every Ollama model (`ollama_unload_all`, lines 260-275), restart Strata if this run stopped it and no fixer is alive, delete `GPU-REQUEST` only if it still names our PID.
- Fixer side: `qwenfix.py` `yield_gpu_if_requested` (424-440) stops Strata when `GPU-REQUEST` appears, writes `GPU-FREE`, waits for the requester to go away, deletes `GPU-FREE`. Strata needs 14000 MiB free (`qwenfix.py:367-368`).
- Triage holds the lease for the whole run (`with lease if needs_model`, run_once), not per call.

### 2.10 Outputs of triage (all under `PROG/research/reviews/luna-new-triage/`)
`queue/{easy,needs_context,hard}.jsonl` (atomic publish), `COUNTS.json`, `decisions.jsonl` (append-only journal: every new finding, dropped or queued, with reason, joined cluster, realness, difficulty, both model digests), `realness.jsonl`, `difficulty.jsonl`, `pair-judgements.jsonl`, `embeddings.npz`, `metadata.json` and `model.json` (campaign pins, `pin_campaign`), `TRIAGED-PASSES` (one row per triaged pass), `triage.log`, `watch.log`, `watch.pid`, `.lock`.

---

## 3. Negative control ("red proof", `RT/qwen/negctl.py`)

### 3.1 Algorithm (`prove(wt, base, run_dir, report_text)`, lines 88-159)
1. Changed files = `git diff --name-only base..HEAD`. Product files = `.cpp|.h|.hpp|.c|.cc` not under `tests/`, `docs/`, `data/manual/`, `tools/mcp-zene-control/` (lines 18-19, 96-97). Changed tests = `tests/*.cpp|py`.
2. Not judged (`ok: None`) when: no product change, no changed test, or dirty tree (line ~98); no `build/tests` (`no build tree`); `ctest -N` fails; no CTest test matches a changed test stem or a name in the report (`report_tests` parses `ctest -R` regexes from report text, lines 41-47); the test list does not close over the selected tests (`execution_tests`); a test's binary has no build target (`build_targets`, 69-86; Python/bash tests need only `zene`).
3. Save the reverse patch `negctl/product.patch`, `git apply -R` it (line ~112). Build the targets (`cmake --build build --target ... -j4`) and run `ctest -R <anchored regex> --output-junit` (timeout 600 per test). In a `finally`, `git checkout HEAD -- <product files>` (line ~126).
4. Rebuild and run again with the product restored (lines 129-134). `clean = git status --porcelain` empty, otherwise `ok: None` (line 140-141).
5. Judge with `ctest_evidence.inspect_result` on each JUnit file: the green run must be judged and must pass (`sr == 0`); the red run must be judged. If the reverted build failed, red is "counts as red under the build-fail contract". If the reverted run failed but no selected test is among its failures, red is set to not judged (line 148-151).

### 3.2 Verdicts
- `ok: False`: `rr == 0`, the selected tests pass with the product reverted. "they do not prove the fix" (line 154-155).
- `ok: None`: green run failed (`sr != 0`, "the tests also fail WITH the change restored"), or the execution could not be established (line 156-157 and the `judged` checks).
- `ok: True`: red fails (build failure or test failure) and green passes. `detail` says "the build fails without the change" or "they fail without it (rc N)".
- Result keys: `tests`, `execution_tests`, `product_files`, `reverted_build_rc`, `reverted_rc`, `restored_build_rc`, `restored_rc`, `tree_clean`, `reverted_tests`, `restored_tests`.

### 3.3 What it proves (and does not)
- Proves: the selected changed tests (name match or report-named) fail when the branch's product C++ is removed and pass when it is restored, in this worktree and build.
- Does not prove: that all acceptance criteria are covered; that a test not matched by name or stem was exercised; anything about non-C++ product changes (CMake, QML, JSON, data files are not reverted, so a CMake-only fix is never negative-controlled); that the test is deterministic (no check; see the submit-check items in BLUEPRINT 8.1).

### 3.4 Callers
- Only `qwen/test_review_sweep.py:6` imports `negctl` among the files grepped. The production call site was not located (unverified). Its result is consumed by `qwenfix`/`merge` as a "MECHANICAL PROOF" note (see `test_priority_recovery.py:117-132`, which expects `negctl_note(rec)` to read a `negctl.proof_base` value; the reader is `qwen/` code not read).

---

## 4. Benchmark and metrics

### 4.1 Per-attempt rows (`qwen/benchmark.py`)
- Docstring 1-19. One row per attempt: `runs/<slug>.r<round>/record.json` (fixer sessions) and reviewer records. Success set `SUCCESS = {ACCEPT, ACCEPT-NOTE, ACCEPT-FIXED, CONFIRM}` (benchmark.py ~line 27); features need both Luna passes. Pending attempts (still in QA) are excluded from rates; `no-result` and `archived` `runs/_free-limit`, `runs/_usage-limit` are not attempts.
- Token counts per harness: parsers for `turn.completed` events (MiniMax `mcode exec`, benchmark.py:87) and `result` events (Claude `haiku-exec` stream-json, :98); Luna/Claude total-only logs; `TOKEN_CACHE = tokens-cache.json`.
- Model aliases (`ALIASES`, line 142-144): `luna` -> `gpt-6-luna`, OpenCode free / Space Bunny / MiniMax variants mapped to a shared label.

### 4.2 Weights (difficulty)
- Bugs: `bug_pct` (line 177-204) gives Clef's pairwise percentile for bugs in `BUG-RANK.json`; weight = 1 + 2 x pct (line 228, 261). Bugs without a rank fall back to tier weights `BUG_WEIGHT` (line 13-15: easy 1, unclassified 1.5, needs_context 2, hard 3).
- Features: 1 + 2 x percentile of the 0.5.0 feature sort, default 0.5 when missing (line 296 region).
- Claude lanes: flat 1.5 (line 296).

### 4.3 Summary (`summarise`, lines 307-380)
Per model and per kind, with the block fields: `attempts`, `decided`, `successes`, `success_rate`, `weighted_success_rate` (sum w*success / sum w), `mean_difficulty`, `median_minutes_per_attempt`, `median_minutes_per_success`, `successes_per_session_hour`, `no_result`, `luna_fixed`, `pending`, `first_pass_rate` (round == 1), `mean_cost_per_attempt`, `cost_per_success`, output tokens per attempt and per accept. Cost uses `api-prices.json` and the plan's effective price (`plan_of`, `plan_cost`, lines 435-466).

### 4.4 Output files (`update()`, lines 608-631)
- `qwen/BENCHMARK.json` (full summary), `qwen/BENCHMARK.md` (`markdown()` at 499; the table columns are at ~507: Model, Decided, Accepted, First pass, Difficulty-weighted, Mean difficulty, Min/attempt, Accepted/hour), `qwen/benchmark-history.jsonl` (append-only dated snapshot), `qwen/tokens-cache.json`. Run by hand or after each QA verdict.
- Gap: BLUEPRINT 16.1 describes a logistic fit of acceptance against difficulty with "difference from expected" per model, and says to use it instead of the weighted rate. No logistic fit and no "expected" column was found in `qwen/*.py` (grep, unverified for other directories). The code reports the weighted rate as its headline column.

### 4.5 Daily digest (`qwen/digest.py`)
- Runs from `zene-digest.timer` (unit exists in `RT/systemd/`), sends through `notify.send` (line 147) to the owner's configured backend.
- Content (main, lines 97-147): accepted bug fixes (+ batched), accepted features, sent back, escalated, pre-review bounces (from `logs/qa.log`, `logs/fix.log`); "Found: N new bugs triaged by Clef" = sum of `queued` in `TRIAGED-PASSES` timestamped since the window (lines 108-111), which is the queued count, not the raw find count; trains promoted (`logs/merge-train.log`); usage from `USAGE.json` (Claude seven-day, OpenCode Go monthly); systemd `is-active` for zene-fix, zene-qa, zene-patrol, zene-triage, zene-scope, with patrol and triage not reported down while `PATROL-HOLD` exists (lines 119-121); lanes enabled from `LANES.json`; `*-HOLD` files; fix base.
- `weekly_scorecard()` (line 73) writes `DIGEST-WEEK.json`, a weekly snapshot of integrated and work counts.

---

## 5. Config knobs for these stages

| File | Key / argument | Default | Effect |
|---|---|---|---|
| `qwen/patrol-run.sh` | `PATROL-DISABLED` file | absent | any content: patrol never starts (lines 3-6) |
| `qwen/patrol-run.sh` | `PATROL-ENGINE` file | absent (luna) | `beam` sends finding to OpenCode Beam, bypasses hold and usage gate (14-17) |
| `qwen/patrol-run.sh` | `PATROL-HOLD` file | absent | Luna finding held; text is printed (18) |
| `qwen/patrol-run.sh` | `USAGE.json` `luna_weekly_used` | stop at 50 | runner stays stopped at >= 50 (19-20) |
| `qwen/FIX-BASE` | branch name | read at start | the revision the finder reads |
| `patrol/patrol.py` | `--workers` | 3 | parallel slices |
| `patrol/patrol.py` | `--slice-kb` | 230 | slice size in KB |
| `patrol/patrol.py` | `--passes` | 0 | 0 = until STOP |
| `patrol/patrol.py` | `--no-upstream`, `--with-vendored` | off | upstream LMMS files and vendored libs in slices |
| `patrol/patrol.py` | `UPSTREAM_BASE` | 4e677cb6c6ab | base for inherited diffs (29) |
| `patrol/patrol.py` | `DATA_TABLE_BYTES` | 300000 | larger files skipped (65) |
| `patrol/patrol.py` | `BEAM_MODEL`, `BEAM_DIR` | opencode-go/beam-free, ~/.cache/zene-tmp/patrol-beam | Beam engine (155-156) |
| `patrol/patrol.py` | `ANGLES` | six angles | rotated per pass (31-43) |
| `patrol/patrol.py` | retry sleep | 300 x attempt | per failed slice (187, 203) |
| `patrol/triage_new.py` | `--interval` | 600 s | watch poll |
| `patrol/triage_new.py` | `--repo`, `--out`, `--host` | zene-ui, luna-new-triage, 127.0.0.1:11434 | triage inputs and outputs |
| `patrol/triage_new.py` | `Config.poll` | 15 s | GPU lease poll |
| `patrol/triage_new.py` | `REVIEW_TOP, REVIEW_MIN, REVIEW_CHUNK` | 2, 0.20, 4500 | prior review evidence (module header) |
| `patrol/triage_new.py` | `STRATA_URL`, `OLLAMA_URL` env | 8081, 11434 | GPU handshake targets |
| `patrol/triage_new.py` | `_wait_vram` | 11000 MiB, 300 s | proceed after timeout even if not free |
| `patrol/dedup.py` | `DEFAULTS` lo / hi / t | 0.84 / 0.94 / 0.40 | dedup bands and linkage distance (29) |
| `patrol/classify.py` | `disposition` thresholds | 0.75, 1.5, 0.25, 3, 2 | realness rules (56-72) |
| `patrol/difficulty.py` | `label` thresholds | 0.85, 0.25, 0.75 | easy / hard / needs_context (27-32) |
| `patrol/bug_difficulty_sort.py` | `QUESTION`, sha parity order | fixed | pairwise question and order (39, 117-119) |
| `patrol/retriage_v2.py` | `LIKELY_FIXED_AT`, `STALE_AT` | 0.25, 0.50 | still-present thresholds (38-39) |
| `patrol/root_causes.py` | `SIM_LINK`, `SIM_PATTERN`, `MAX_IDENT_SPREAD`, `MAX_FAMILY`, `CUT`, `JUDGE_THRESHOLD` | 0.80, 0.72, 25, 25, 0.18, 0.25 | family linking (58-63) |
| `patrol/root_causes.py` | `ROOT_CAUSE_MAX` (qwenfix) | 6 | members per root-cause job (qwenfix.py:477) |
| `patrol/stopping.py` | confidence, threshold, alpha | 0.75, 0.25, alpha | sweep stop rule (header) |
| `patrol/clef_client.py` | `HOST`, `MODEL`, `retries` | 11434 /v1/systemone, clef-flash, 4 | client (20-21, 34) |
| `qwen/negctl.py` | build timeout | 3600 s | `sh()` returns 124 on timeout (33) |
| `qwen/negctl.py` | ctest per-test timeout | 600 s | red and green runs (`--timeout 600`) |
| `qwen/negctl.py` | `NOT_PRODUCT` regex | tests/, docs/, data/manual/, tools/mcp-zene-control/ | what is not reverted (18-19) |
| `qwen/benchmark.py` | `BUG_WEIGHT`, `SUCCESS` | tiers 1/1.5/2/3; four verdicts | scoring (13-15, 27) |

---

## 6. Pitfalls visible in code

- P1. Beam bypasses the hold and the usage ceiling. `patrol-run.sh:14-17` returns before the `PATROL-HOLD` check (18) and the 50 % check (19-20). The hold text says "remove this file to let the patrol run again", while the file still exists; with `PATROL-ENGINE=beam` the hold has no effect on finding. Any operator reading the hold as "finder is stopped" is wrong.
- P2. Silent coverage loss. A slice that fails 4 times is only a status line (patrol.py:271-272). The pass still gets "finished" (280), and `pass_states` marks it finished, so triage treats the pass as fully covered.
- P3. Weak duplicate key. `key_of` (patrol.py:221-223) is the file basename plus the first 8 **alphabetically sorted** distinct 4+ letter words of the title. Two different bugs in files with the same basename and similar titles share a key and the second is written with `duplicate: True`; triage then drops it with no embedding check (triage_new.py:811-820). The key is not the title's first words, so it is unstable across wording changes.
- P4. Rows are never removed. `record` writes duplicates too (patrol.py:231-234); all filtering happens later, so `findings.jsonl` grows and the frozen-snapshot prefix check (triage_new.py:414-424) becomes the only guard that the file was not rewritten.
- P5. Two different default output locations. `patrol.py` defaults (`--repo zene-survey`, `--out` = `HERE/../../research/reviews/luna-patrol`) do not match where the runner runs (`PROG/research/...`, `--repo zene-cachyos`). Any manual run without the flags writes somewhere else (the default resolves under `~/.local/share/research/`, which does not exist; unverified in practice).
- P6. Triage repo default. `Config.repo` defaults to `PROG/zene-ui` (triage_new.py:154-168) and the systemd unit passes no `--repo`, while the finder reads `zene-cachyos`. Pass revisions are resolved with `repo.full(rev)`; if `zene-ui` does not contain them, triage refuses (run_once, 913-; "refuse before touching the GPU"). Whether the two repos share history was not checked (unverified).
- P7. GPU lease edge cases. (a) `_foreign_request` calls `proc_alive(holder, "")` with an empty needle (triage_new.py ~ 307-310), so any live process with a reused PID blocks the lease forever. (b) After `GPU-FREE` or the fixer-gone condition, `_wait_vram` gives up after 300 s and proceeds anyway. (c) `stop_strata` signals the process group of whatever listens on port 8081 without checking its command line; this is the kind of kill the owner's "never kill an unverified PID" rule forbids.
- P8. Documented method differs from code. `bug_difficulty_sort.py:111-120` asks one order per pair (chosen by hash parity) while its docstring and BLUEPRINT 5.3 say both orders. Fixing the docs or the code is a decision, not a refactor.
- P9. Two Clef clients with different retry and error semantics (`classify.post` 3 attempts, `clef_client.post` 4 attempts with a cache). Behaviour differs under outage, and only `clef_client` has the answer cache.
- P10. Realness drop is permanent for the cluster until the context changes, but `realness.jsonl` keys include the current-code context, so a later repair changes the key and triggers a new call. Cost grows with every base change.
- P11. `negctl` treats a build timeout as a build failure (sh returns 124, negctl.py:38) and a build failure with the product reverted as "red" (`ok: True`). A compile error in the test file (for example a test that refers to a new API) therefore counts as proof. The judge does not inspect the compiler output.
- P12. `negctl` is not safe for concurrent use of one worktree: it applies and reverts product files in place and runs builds there. A concurrent edit or build in the same worktree invalidates both the red and the green result (see the owner's "no edits during a bar" rule).
- P13. Benchmark headline mismatch. BLUEPRINT 16.1 wants a difficulty-adjusted acceptance (logistic fit); the code's headline is the weighted rate, which the blueprint says not to use. Feature weights default to 0.5 percentile when missing (benchmark.py ~296), so an unranked feature looks medium difficulty.
- P14. Digest "Found" is the queued count after triage, not the raw find count, so a pass of 40 findings with 30 repeats reports 10.
- P15. Dead code in the finder. The `light_cmd` / haiku branch (patrol.py:129-148) is unreachable because `light_engine()` returns "luna". Remove, or document as a reserved switch.
- P16. Unverified in this read: how `zene-triage` gets its WorkingDirectory for the relative `tools/luna-patrol` path; which of `retriage_open` or `retriage_v2` the fixer queue reads; the production caller of `negctl.prove`.

---

## 7. Rust requirements

### 7.1 A `Stage` plug-in trait (proposal)

```rust
pub trait Stage: Send + Sync {
    /// Stable name used in config, logs and journal rows.
    fn name(&self) -> &str;
    /// Typed artifact keys this stage reads (e.g. "patrol.pass_complete", "findings.jsonl#rows").
    fn inputs(&self) -> &[ArtifactKey];
    /// Typed artifact keys this stage writes, append-only where the journal says so.
    fn outputs(&self) -> &[ArtifactKey];
    /// When it runs: Watch { poll }, Cron(expr), OnEvent(kind), Manual.
    fn schedule(&self) -> &Schedule;
    /// Resources the stage must hold while it runs: GPU lease, ollama model, network, cpu slots.
    fn resources(&self) -> ResourceSet;
    /// Deterministic key of one unit of work (pass, cluster, pair, bug) so a re-run skips done work.
    fn unit_key(&self, unit: &Unit) -> UnitKey;
    /// Run one unit; the result is a journal row, never a mutation of prior rows.
    fn run(&self, ctx: &mut StageCtx, unit: Unit) -> Result<Verdict, StageError>;
}
```

Concrete kinds implement the trait through one generic runner, so a new finder, classifier or check is config plus at most one implementation:

- `Finder` (inputs: git revision, file sets; outputs: `findings` rows; resources: engine). Parameters: `engine = luna | beam`, `angles`, `slice_kb`, `workers`, `stop = file | passes`.
- `Classifier` (inputs: findings + code context; outputs: answer rows). Parameters: `questions` (key, kind `score|noul|choice`, instructions, criteria), `disposition` rules as data (a list of `{when: [{key, op, value}], then: label}`), so the four realness rules and the three difficulty rules are data, not code.
- `Dedup` (inputs: findings + embeddings + known clusters; outputs: decisions). Parameters: `lo`, `hi`, `t`.
- `Check` (negctl-style: inputs: branch and report; outputs: `{ok, detail, evidence paths}`). Parameters: `product_globs`, `test_globs`, `not_product_globs`, timeouts.
- `Metric` (inputs: attempt records; outputs: summary tables). Parameters: weight rule, success set.
- `Notifier` (inputs: summaries; outputs: message).

Config (TOML, one table per stage), for example:
```toml
[[stage]]
name = "finder.luna-general"
kind = "finder"
engine = "luna"           # or "beam"
angles = ["general", "threads", "undo", "lifetime", "edges", "ui"]
slice_kb = 230
schedule = { watch = "10m" }
resources = { engine = "luna", gpu = false }
enabled = true
```

Stages declare their inputs and outputs so the runner can build the order (finder -> dedup -> realness -> difficulty -> queue) and reject a config where a consumed artifact has no producer. Enable and disable is a config flip. The trait only needs `run`, `unit_key` and the declared artifacts to be generic; the rest is stage-specific.

### 7.2 What can be simplified in the Rust version
- Drop the Haiku branch and `light_engine` switch (unreachable). Drop the `key_of` duplicate path; use embeddings only (P3).
- Replace `STATUS.md` text parsing with a typed pass-state journal (`pass_started`, `slice_done`, `slice_skipped`, `pass_finished`). The current regex coupling (triage_new.py ~ lines 46-50) becomes a schema.
- Replace the `flock` lock and the append-only JSONL journals with one SQLite (WAL) store with the same row shapes; keep the JSONL export for the existing tools during the transition.
- One question-set mechanism for realness, difficulty and retriage, instead of three scripts with copied constants (the scope string is currently guarded by a test that compares text, `test_triage_new`).
- Fold `retriage_open` into `retriage_v2` once the fixer reads only one of them (P16).
- Keep the `stopping.py` math as a pure function (it has a `selftest`), and expose it as a `Check`.
- Negctl: keep the same algorithm; make it refuse to run in a worktree with a running build (P12) and treat timeouts as "not judged" (P11).

### 7.3 What can keep calling an external helper at first
- The finder engines: `codex exec` (Luna) and `opencode run` (Beam) as subprocesses with stdin, exactly as now. They are CLI tools with their own auth; reimplementing them is not in scope.
- Clef and embeddings: HTTP JSON to Ollama on 127.0.0.1:11434. This is simple enough to call directly from Rust (reqwest or ureq). It can start as a subprocess to `clef_client.py` only if the Python prompts (`classify.QUESTIONS`, `difficulty_v2.QUESTIONS`, `dedup.QUESTION`) are moved to data first.
- The pairwise sort: Clef HTTP calls; the merge-sort and binary-insertion logic is small and can be Rust from the start, with the Clef call behind a trait so it can be tested with a fake.
- `negctl`: keep shelling out to `git`, `cmake`, `ctest`; parse JUnit XML in Rust (`ctest_evidence.inspect_result` is the reference; read it before porting).
- Digest and notifications: keep `notify-me` / `notify.send` as an external command at first.
- The GPU handshake: keep the existing file protocol (`GPU-REQUEST`, `GPU-FREE`, `fix.pid`) byte-compatible while the Python fixer still runs, so the Rust triage can share the GPU with `qwenfix.py`. Replace `stop_strata` with a PID/command-line check first (P7c).

### 7.4 Suggested first port order
1. Typed pass-state and journal (no model calls): pure functions over `STATUS.md`, `findings.jsonl`, `decisions.jsonl`; test against the existing journals (the frozen snapshot prefix check is a ready fixture).
2. Dedup link and dispositions as pure Rust with the same thresholds; compare decisions on the existing journal rows.
3. Clef and embedding HTTP client plus the question sets as data.
4. Finder runner (subprocess), then negctl, then metrics and digest.

Unverified items to re-check before porting: the relative-path behaviour of `zene-triage.service`, the production caller of `negctl.prove`, the live retriage variant, the logistic metric (BLUEPRINT 16.1), the `zene-ui` vs `zene-cachyos` history, and the `stopping.py` callers.
