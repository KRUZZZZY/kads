# 02 - run_job, dispatch loop, QA/review loop, verdicts, reworks

Source: `/home/kruzzzzy/.local/share/zene-bunny-fix/qwen/qwenfix.py`, lines 1650-3266 (read in full).
Out-of-range helpers are named only; their behaviour is marked **unverified**.
Line numbers are `qwenfix.py` line numbers. "ROOT" = `~/.local/share/zene-bunny-fix/qwen` (the directory holding the flag files), "D" = the dict of queue directories (defined outside range; keys used: `runs`, `state`, `rework`, `parked`, `qa/pending`, `qa/reviews`, `qa/done`, `logs`).

---

## 1. Job lifecycle as a state machine

### 1.1 States and the outcome strings actually written

| State / outcome string | Written at | Meaning | Terminal? |
|---|---|---|---|
| (queued) | `next_item` / `next_claude_item` (outside range, selected at 2199-2221, 2251, 2279) | item not yet claimed | no |
| `batched` | 1666-1667 | companion of a same-file/root-cause batch reserved before the session | no (cleared at 1919 or on accept) |
| claimed | `claimed` set in fix_loop (2177, 2225, 2256, 2286-2287) | in-memory only, one coordinator thread | n/a |
| `build-failed` | 1674-1678 (`workflow_runtime.build_failed`, outside range) | `prepare_tree` failed; rework file NOT removed | unverified |
| `running` | 1803 (record.json only) | session about to launch | no |
| session | `run_session` (1817) | Claude / OpenCode / Luna / Qwen session | no |
| `infrastructure-paused` | 1849 | Claude pre-work provider failure (rc 75, HEAD unchanged); rework written with resume, 15 min account pause | no |
| `reserve-paused` | 1867 | 96% banked-reset reserve tripped after the session; rework written | no |
| usage-limit (no state) | 1875-1887 | session archived to `runs/_usage-limit`; not an attempt | no |
| free-limit (no state) | 1833-1837 | OpenCode rc 75 with no HEAD change; archived to `runs/_free-limit` | no |
| `precheck` | 1956 / 1992 | mechanical submit-check FAIL or negative-control FAIL; same session re-bounced once | no |
| `in-qa` | 2002 | commits exist; record in `qa/pending` | no |
| `retry` | 2012 | no commits, round < max_rounds; rework with a retry note | no |
| `no-result` | 2015 | no commits and round budget exhausted; features parked, bugs `bug_escalate` (outside range) | yes (escalated) |
| `driver-error` | 2035-2037 (run_job catch-all) | unexpected exception; record parked, rework file deleted | yes (parked) |
| `qa-driver-error` | 3117 | QA driver exception after one retry; parked | yes |
| QA verdict strings (`ACCEPT`, `ACCEPT-NOTE`, `ACCEPT-FIXED`, `CONFIRM`, `REWORK`, `DISPUTE`, `REJECT`, `QA-ERROR`) | 3019 (`rec["outcome"] = verdict`) | final review outcome, written to the pending file before it is moved | see below |
| `accepted` | 3032 (state file) | accepted; ACCEPTED row written | yes (merge train takes over, outside range) |
| `rework` | 3072 | verdict REWORK/DISPUTE within budget; rework file written | no |
| `parked-<verdict lower>` | 3078 | feature verdict not accepted, budget exhausted; parked for tier escalation | yes (features) |
| bug escalation | 3086 -> `bug_escalate` (807) | bug verdict not accepted / budget exhausted | outside range |

Two QA-side aliases: `"accepted"` in the state file is written only for the accept branch; `rec["outcome"]` keeps the raw verdict string (3019).

### 1.2 Transitions (as coded)

```
queued --(fix_loop picks, 2189-2295)--> claimed --(fix_one)--> running
running --(session rc, commits?)--
    usage-limit / free-limit / infra / reserve  -> requeue, no attempt spent (raise LunaLimit / FreeModelLimit)
    build failed                                 -> build-failed (no requeue)
    commits, pre-check FAIL (once)              -> precheck -> same session (rework, precheck_bounced)
    commits, negctl FAIL (once)                 -> precheck -> same session (rework, negctl_bounced)
    commits (else)                              -> in-qa (qa/pending)
    no commits, rnd < max_rounds                -> retry (rework, round+1)
    no commits, rnd >= max_rounds               -> no-result (feature: parked; bug: bug_escalate)
qa/pending --(qa_one)--> verdict
    no usable verdict (x1)                      -> stays pending (qa_failures=1)
    no usable verdict (x2)                      -> QA-ERROR -> escalation path
    limited reviewer                            -> stays pending, not counted
    REJECT-like without evidence (x1)           -> stays pending, reviewer asked again (qa_unfounded)
    REJECT-like without evidence (x2)           -> ACCEPT-NOTE (accepted with notes)
    ACCEPT/ACCEPT-NOTE/ACCEPT-FIXED/CONFIRM     -> accepted (fix); feature code-stage -> feature-stage pending first
    REWORK/DISPUTE, rnd < budget                -> rework (round+1), resume same session
    REWORK/DISPUTE, budget exhausted; REJECT    -> escalation (bug) / parked (feature)
```

Feature units have a second QA stage: an accept at `qa_stage == "code"` (3005-3013) sets `qa_stage="feature"` and returns with the same file in `qa/pending`; the feature verifier then runs (out file `*.feature.md`, 2896).

---

## 2. run_job step by step

### 2.1 Entry: `run_job` (2026-2040)
- Calls `workflow_runtime.run(job, rework_file, engine, fix_one, globals())` (2028, outside range, **unverified**: it presumably wraps `fix_one` and handles issue claims/ledger).
- `LunaLimit` -> logs and returns (2029-2030). `FreeModelLimit` -> logs (2031-2032).
- Any other `Exception` -> writes `parked/<s>.json` (`outcome: driver-error`), `state/<s>.json`, **deletes the rework file** (2038-2039), logs. No retry. (Contrast QA, which retries once, 3102-3117.)

### 2.2 `fix_one(job, rework_file, engine)` (1655-2023)
1. **Run dir**: `runs/<slug>.r<round>` created (1658-1659). If `feature_ladder.enabled()` the packet is frozen (1660-1661, outside range).
2. **Batch reserve**: each companion gets `state/<slug>.json = {outcome: batched, batch_of}` (1666-1667) before any work.
3. **Worktree prep**: `prepare_tree(item, run_dir)` (1668, def 1119, outside range; **unverified** content: branch creation and freshening are inside it). Returns `(wt, branch, err)`.
   - If `err` starts with `zene build failed` and the item has `ci_source_sha`, the failure is converted into a "PINNED CI BASELINE BUILD IS RED" note and the job continues (1670-1673).
   - Any other `err` -> `build-failed`, record written, `build_failed` called, return (1674-1678). **The rework file is not removed on this path** (see pitfalls).
4. **Dirty-tree preservation**: unless `reserve_resume_dirty`, `save_leftovers(wt, run_dir/"pre")` (1679-1680).
5. **Head snapshot**: `head0 = rev-parse HEAD` (1681).
6. **Integration**: if `item.integration`, `integration_jobs.apply(item, wt, run_dir)` (1682-1683, outside range).
7. **Freshen conflict note**: if `run_dir/freshen.txt` exists its text is prepended to `notes` (1684-1685). (The freshen step itself is in `prepare_tree` / outside range; **unverified**.)
8. `logs/` dir created (1686). `priority_recovery.session_logs` if flagged (1687-1689).
9. **Control feedback** merged into notes (1690-1691).
10. **Brief**: `fix_brief(...)` (1692), evidence note (1693-1694: `evidence_base` = integration target_commit, else ci_source_sha, else merge-base with `ROOT/FIX-BASE`, else head0). Written to `brief.md` (1695). `job-kind.txt` = feature|bug (1697).
11. **Model routing** (1698-1732):
    - If `feature_models()` non-empty: features get `prefer-models.txt` = the unit tier's models and `exclude-models.txt` = the rest of `OPENCODE-FREE.json` models (1701-1704). Bugs exclude every feature model not in `BUG-PREFER.json` (1713), then prefer `trial_pick()` followed by `BUG-PREFER.json` models (1714-1718).
    - Else: `prefer_models` item field, or `BUG-PREFER.json` for bugs (1720-1729). Size != "S" features exclude `SMALL_CONTEXT_MODELS` (`deepseek-v4.1-flash-free`, 653, 1730-1732).
12. **Oversized resume**: `drop_oversized_resume` (1733, outside range).
13. **Resume logic**:
    - OpenCode with `job.resume`: a short "review of your work" brief replaces the full brief, written into `resume.json` with the model as the only preferred model (1734-1743).
    - Terra-priority OpenCode: prefer `terra_priority.deepseek_models()` (1744-1748).
    - Claude: lane must exist in `LANES.json` else `RuntimeError` (1749-1752, which lands in run_job's catch-all). `feature_ladder.select`, then `claude_accounts.account_for(lane, job)` (1753-1754, outside range). Account persisted to the rework file when present (1756-1757). The brief gets the Claude trailer and a "## This run" section saying at most -j4 (1763-1766). **Claude resume** only when `resume.engine == "claude"`, `session` set, and `model == lane.model` (1768-1772); brief replaced with the review-round text.
    - Luna resume only when `light_engine() == "luna"`, `resume.engine == "luna"`, and `model == light_model()` (1774-1782), via `luna-resume.json`.
14. `brief += evidence_note` and rewrite `brief.md` (1783-1784).
15. Engine name / model / harness recorded (1785-1799). Harness strings: Luna = `codex gpt-6-luna max` or `haiku-exec claude-haiku-5-5 <effort>`; OpenCode = `opencode run (verified free models only)`; Claude = `haiku-exec <model> <effort> (Claude lane <name>)`; Qwen = `mcode qwen/strata`.
16. **Pre-launch record**: `record.json` with `outcome: running` (1802-1803). Control feedback delivered (1804). `workflow_runtime.session_started` (1805).
17. **Session launch** (1806-1819): `session.log` opened; env from `session_env()`; for Luna+Haiku `HAIKU_EFFORT`; for Claude `claude_accounts.environment(...)` plus `HAIKU_MODEL`, `HAIKU_EFFORT`, `HAIKU_FALLBACK=""`, `HAIKU_PERSIST=1`, `HAIKU_SESSION_OUT=claude-session.json`, `HAIKU_RESUME`. `run_session(session_command(...), brief, lf, env, run_dir, s, name)` (1817). `OSError` -> `rc = 124` (1818-1819).
18. Post-run: `claude_accounts.observe_run` (1820-1824); `workflow_runtime.capture_luna` for Luna-in-Luna mode (1825-1826).
19. `head1 = rev-parse HEAD` (1827).

### 2.3 Limit and infrastructure handling (no attempt spent)
Order matters; the first matching branch wins:
- **OpenCode free limit** (1828-1837): `rc == 75`, HEAD unchanged, clean tree -> move run dir to `runs/_free-limit/<name>-<ts>`, raise `FreeModelLimit` (job stays queued; rework file untouched).
- **Claude infra** (1838-1855): `rc == 75` and HEAD unchanged. Sets `job.reserve_resume_dirty`, saves `claude-session.json` as `job.resume` (with account), writes the rework file, writes `claude_accounts.flag(account,"INFRA")` with a 15-minute expiry (1847-1848), state `infrastructure-paused`, archives to `runs/_infrastructure`, raises `LunaLimit`. The comment (1839-1840) says "no attempt is spent".
- **96% banked-reset reserve** (1856-1874): `guard_provider` = codex (Luna-mode), claude (Claude lane, or Haiku-mode Luna), else None. `reset_reserve.paused(provider, account)` (1858) -> persist the session as resume, note "Continue the SAME checkout", write `reserve-paused`, rework file, archive to `runs/_usage-limit`, raise `LunaLimit`. **Note this check runs after the session has already run**, not before dispatch (see pitfalls).
- **Claude usage limit** (1875-1881): `rc != 0`, HEAD unchanged, `note_luna_limit(session.log, claude_accounts.flag(account,"LIMIT"))` true -> save leftovers, archive to `_usage-limit`, write the job back to the rework file, raise `LunaLimit` (lane waits until the flag's time). The f-string at 1881 nests `"LIMIT"` inside an f-string delimited by `"`; that needs Python 3.12+ (PEP 701). **Unverified** which interpreter runs it.
- **Luna usage limit** (1882-1887): `rc != 0`, HEAD unchanged, `note_luna_limit(session.log)`. Archives and raises `LunaLimit`. **No rework file is written here.**

### 2.4 After the session
- Housekeeping: if HEAD moved, `workflow_evidence.housekeeping(wt, base, item)` (1888-1895); failure is recorded as `housekeeping_error` and does not park.
- `commits = log head0..head1` (1896); `leftovers = save_leftovers(wt, run_dir)` (1897).
- **Verdict scrape of the fixer report**: `docs/qwen-fixes-2026-10/cluster-<slug>.md` (REPORT_DIR, 66; 1898). `re.search` for `IMPLEMENTED|FIXED|ALREADY-FIXED|FALSE-POSITIVE|NEEDS-CONTEXT|BLOCKED` (1901). **First match, not last**; this is the fixer's own `qwen_verdict`, used only as a hint.
- `changed` / `code_changed` (excludes REPORT_DIR, 1903-1904). Integration outside-patch check (1905-1906).
- `rec.update(rc, minutes, head_before, head_after, commits, files, leftovers, qwen_verdict, finished)` (1907-1908). `report_stale` set when verdict exists, rnd > 1, commits, and the report was not changed (1909-1910).
- **Batch handling** (1911-1922): `batch_verdicts` parsed from the report. If commits exist, companions whose verdict is FIXED / ALREADY-FIXED / FALSE-POSITIVE / IMPLEMENTED stay in the batch; the others have their `state` file unlinked and are dropped from `item.batch`.
- `workflow_evidence.summarize` (1923). `record.json` written (1924). **`rework_file.unlink()`** if a rework file was passed in (1925-1926). This is the moment a rework job is consumed.

### 2.5 Pre-submit check (1927-1961)
Runs only if `commits` and not `job.precheck_bounced`. Calls `submit_check.check(wt, cluster, item, evidence_dir)` (outside range). FAIL rows -> `bounce` job: same `item` with `round_base + 1`, `round = rnd + 1`, notes "AUTOMATED PRE-REVIEW CHECK ...", `precheck_bounced=True`, `resume` taken from whichever session file exists (opencode / claude / luna). State `precheck`. Return. Exceptions in the check are swallowed and the item goes to QA unchecked (1935-1937).

### 2.6 Negative control (1962-1994)
Runs only if commits, code changed, and not `negctl_bounced`. `workflow_evidence.prove(wt, base, run_dir, report, negctl.prove)`, where `base` is the integration target, else `ci_source_sha`, else merge-base with FIX-BASE. The result `nc` is stored in `rec.negctl`. `nc.ok is False` -> bounce with **both** `negctl_bounced` and `precheck_bounced` set, the proof detail in the notes, and state `precheck`. `ok is None` (not judged) passes through.

### 2.7 Result recording (1995-2023)
- **commits**: `kind = feature` if `is_feature`, else `fix` if `code_changed`, else `claim` (1996). Lane name recorded for Claude. Record written to `runs/.../record.json`. Written to `qa/pending/<slug>.r<rnd>.json`. State `in-qa` (2001-2002).
- **no commits, rnd < adaptive max_rounds** (2004-2013): `retry` rework with the note "Your previous session (rc=...) ended without committing anything"; no resume is attached. `adaptive.settings()["max_rounds"]` is outside range.
- **no commits, budget exhausted** (2014-2023): `no-result`. Features: `parked/<s>.json` and state (features_queue moves them up a tier, comment 2017), batch companion state files removed. Bugs: `bug_escalate(item, rnd, reason)` (outside range).

---

## 3. QA / review loop

### 3.1 Who reviews
- `qa_loop` (3129). Default reviewer in `qa_one` (2886): `luna` if `luna_available()` or `LOCAL-QWEN` exists, else `qwen`.
- **Luna** (`codex exec -m gpt-6-luna -c model_reasoning_effort="max" -c approval_policy="never" -s danger-full-access -C wt --ephemeral -o <out> -`, 2908-2911, wrapped by `light_cmd` when Luna is the light engine).
- **Haiku second reviewer** (`reviewer == "haiku"`): same codex argv passed to `HAIKU_EXEC`, with `HAIKU_EFFORT = HAIKU_QA_EFFORT` env or `"high"` (2912-2913). `needs_luna` (`fixed_by_haiku`, outside range) keeps Haiku off Haiku-made fixes (3201, 3207).
- **Qwen** (`qwen` reviewer): `mcode exec --config ... --model QWEN_MODEL --permission full --prompt-mode coding --effort QWEN_EFFORT --cwd wt --timeout FIX_TIMEOUT --max-steps 250 -o <out> --input -` (2915-2917). Only used when Luna is unavailable and Haiku is not (3179-3183).
- Brief input: `qa_brief` (2711) for Luna/Haiku and `qa_brief_qwen` (2773) for Qwen. Feature units use `feature_qa_brief` (2329), which has a code stage and a feature stage. Both get `review_hooks.reviewer_note`, `prompt_context.stamp`, and control feedback appended (2892-2895).
- Diversity gate `diversity_ok` (3120-3126) wraps `review_diversity.reviewer_ok`; a fault in the gate returns True.

### 3.2 Brief structure (Luna/Haiku bug and claim)
- Verdict menu (2724): `fix` -> `ACCEPT | ACCEPT-NOTE | [ACCEPT-FIXED | ]REWORK | REJECT`; `claim` -> `CONFIRM | [ACCEPT-FIXED | ]DISPUTE`. `ACCEPT-FIXED` appears only when `qa_fix_cfg()` is enabled and the reviewer is Luna (2561).
- Required final fenced JSON: `verdict`, `summary`, `blocking[]` (category, what, evidence), `notes[]`, `rework_instructions`, and, when ACCEPT-FIXED is enabled, `fix_commit`, `focused_tests[]`, `fix_summary` (2408-2409, 2564-2568).
- `goalposts` (2488-2514): round 1 lists every blocking issue; round 2 may add one more round of blocking issues; round 3+ is verify-only (new non-blocking findings become ACCEPT-NOTE).
- `blocking_rule` (2412-2427): categories are the 12 keys of `BLOCKING` (2393-2406): not-fixed, regression, crash-or-data-loss, realtime, ci-compile, test-proves-nothing, weakened-check, new-gate-item, missing-path, out-of-scope, bug-exists, wrong-approach.
- `REVIEW_LIMITS` (2382-2387): problems only in the report are not blocking; this box is Linux only.
- `negctl_note` (2526-2539), `integration_note` (2517-2523), `rereview_note`, `range_text` (2474-2481: whole change is `branch_base..head_after`; the round's own range is noted separately).
- `branch_base` (2461-2471): `ci_source_sha`, else merge-base with FIX-BASE, else `head_before`.

### 3.3 Verdict parsing
- `parse_verdict(text)` (2854-2868): regex `` ```json\s*(\{.*?\})\s*``` `` (re.S), keep blocks containing `"verdict"`, take the **last** one only. JSON decode error or non-dict or non-string or blank verdict -> `None`. The verdict is stripped and uppercased. No fallback to an earlier block (comment 2855-2857).

### 3.4 qa_one decision tree (2881-3087)
1. Old `out` (review file) is renamed to `*.prev-<ts>.md` so a crashed re-run cannot inherit a previous verdict (2896-2900).
2. Review session launched via `subprocess.run(cmd, input=brief, ...)` (2923). Logs: `runs/<s>.r<rnd>/qa-session-<n>.log`, copied to `qa-session.log` (2921-2926). `issue_ledger.start/finish` bracket the review; `cancelled=True` when limited (2919-2933).
3. `dirty = save_leftovers(wt, qa-leftover)` (2927).
4. **Usage limit** (2928-2938): `limited = (rc != 0 and note_luna_limit(log, HAIKU_LIMIT if haiku else None))` OR `reset_reserve.paused(provider, ...)`. If limited: review not counted, `os.utime(path)` (re-queues it to the back by mtime), **return**. No counter.
5. `moved = HEAD != head_after` (2939). `v = parse_verdict(out)` (2940). `qa` dict assembled with rc, minutes, reviewer, reviewer_model, left_tree_dirty, moved_head and the verdict fields (2941-2944).
6. **ACCEPT-FIXED** (2945-2960): only if `not dirty`. For Luna with `qa_fix_cfg()`, `verify_qa_fix` runs; otherwise `(False, "reviewer fixes are off")`. OK -> append the commits and set `qa_fixed_from` / `head_after = new HEAD`. Not OK -> `drop_qa_fix` (reset to head_after, patch kept), verdict becomes DISPUTE (claim) or REWORK (fix).
7. A stray reviewer commit without ACCEPT-FIXED (2961-2962): dropped, but `moved` stays True so step 9 retries.
8. **Accept with evidenced blockers** (2966-2974): ACCEPT / ACCEPT-NOTE / CONFIRM that list a founded blocking entry are converted to DISPUTE (claim) or REWORK (fix).
9. **Unusable verdict** (2975-2986): retry if `v is None`, HEAD moved, dirty tree, `errored_accept` (rc != 0 with an accept verdict), or verdict not in the allowed set. `qa_failures` increments. First failure: file stays pending, `os.utime`, return. Second failure: verdict = `QA-ERROR`.
10. **Founded rejection filter** (2987-3002): for REWORK / REJECT / DISPUTE, `founded_rejection(v)` splits blocking entries into valid (known category, non-empty `what`, evidence matching `EVIDENCE_RE` = `file:line` or `EXIT/rc/ctest <number>`) and invalid. Valid goes to `qa.blocking`, invalid to `qa.dropped_reasons`. If none are valid: first time, `rec.qa_unfounded` is set and the file is re-queued (return; no counter). Second time, `unfounded_rejection=True`, `log_rejection`, and the verdict becomes **ACCEPT-NOTE** with the summary moved into notes (2996-3002). Otherwise `log_rejection` (3004).
11. **Feature code stage** (3005-3013): ACCEPT / ACCEPT-NOTE / ACCEPT-FIXED at `qa_stage == "code"` -> `qa_code = qa`, `qa_stage = "feature"`, `qa_failures` and `qa_unfounded` popped, file rewritten, return.
12. **Commit point** (3014-3086), inside `control_feedback.acceptance_guard(rec, verdict, control_notes, qa)` (outside range, **unverified**). If the guard reports the feedback needs independent evidence, the file stays pending (3015-3017).
    - `rec.outcome = verdict` (3019). `train_ci.queue_verified_repair` for CI-sourced accepts (3020-3022).
    - `write_json(path, rec)` then `path.replace(qa/done/<name>)` (3025-3026).
    - **Accept** (3027-3045): append to the accepted file (see 3.6); state `accepted`; batch companions get their own state and accepted rows (3033-3039); `retire_tree(rec, KEEP_ACCEPTED)` (3040) (default False, so the worktree is removed but the branch kept, 2878); `priority_recovery.after_review` if flagged.
    - **Rework** (3046-3073): `verdict in (REWORK, DISPUTE)` and `rnd < budget`. Budget = `round_base + FEATURE_MAX_ROUNDS` (=2) for features, else `adaptive.settings()["max_rounds"]`. `notes` = the reviewer's summary, the valid blocking list, rework_instructions, full review path. Resume: OpenCode session from `opencode-session.json`, Luna session from `luna-session.json`, Claude session from `claude-session.json` (with `lane` and account) (3051-3070). Rework written to `rework/<s>.json`, state `rework`.
    - **Else** (3074-3086): `retire_tree(rec, True)` (build removed, source kept). Feature: parked with `parked-<verdict lower>` state, batch state removed. Bug: `bug_escalate(item, rnd, "QA <verdict> after N round(s)", notes)` (outside range). REJECT always lands here (no rework), as does REWORK when the budget is spent.
13. `qa_guarded` (3089-3117): `qa_one` then `benchmark.py` subprocess (timeout 300) and `features_queue.py` (timeout 120), both best-effort. Exceptions: first one increments `qa_driver_errors` and re-queues (3102-3110); second moves the file to `parked/` and writes `state/<s>.json = qa-driver-error`.

### 3.5 Verdict semantics (as coded)
| Verdict | Applies to | Effect |
|---|---|---|
| ACCEPT | fix (and claim, if the reviewer picks it) | accepted; ACCEPTED row; branch kept for merge train |
| ACCEPT-NOTE | fix / claim | same as ACCEPT; non-blocking notes travel in the record |
| ACCEPT-FIXED | fix / feature, Luna only, `QA-FIX.json` enabled | reviewer committed a fix; loop verified it (`verify_qa_fix`), then accepted; on failed verify -> REWORK/DISPUTE |
| CONFIRM | claim (also accepted for fix kind at 3027) | accepted (claim = "bug is absent") |
| REWORK | fix | sent back to builder within budget; else escalation |
| DISPUTE | claim | sent back within budget (the claim is contested); else escalation |
| REJECT | fix | never reworked; straight to escalation or feature park |
| QA-ERROR | synthetic | two unusable reviews; goes to escalation with the reviewer's text |

Note on CONFIRM for a fix kind: 3027 accepts CONFIRM regardless of `kind`, and 3046 only routes REWORK / DISPUTE to rework. A fix reviewed with CONFIRM is therefore accepted.

### 3.6 ACCEPTED.tsv formats
Accepted file chosen at 3028: `CI-ACCEPTED.tsv` if `item.ci_source_sha`, else `FEATURES-ACCEPTED.tsv` if `kind == feature`, else `ACCEPTED.tsv`. Row (3030-3031), tab-separated, one line:
```
<cluster> \t <branch> \t <head_after[:12]> \t <verdict> \t <title> \t reviewed-by:<reviewer>\n
```
Batch companions (3037-3039) go to `FEATURES-ACCEPTED.tsv` or `ACCEPTED.tsv`, **not** to `CI-ACCEPTED.tsv`, even for a CI-sourced batch (pitfall). Their row has `reviewed-by:<reviewer> (batch with <main cluster>: <bverdict>)`. The title is not sanitised for tabs or newlines.

Additional rejection log: `REJECTIONS.jsonl` (2442-2449) with at, cluster, round, kind, stage, model, started, reviewer, verdict, blocking, dropped, unfounded.

---

## 4. Dispatch loop: `fix_loop` (2053-2310)

- Startup: writes `fix.pid`, `review_hooks.ready("fix")` (2055-2056). Thread pool `max_workers = max(LUNA_WORKERS,1) + 1 + opencode_free.MAX_WORKERS + 6` (2060). `LUNA_WORKERS` default **16** (71); `QA_WORKERS` default **6** (72).
- `active` map: future -> (slug, engine). `lane_of`: future -> Claude lane name.
- **Per tick**:
  1. Reap finished futures (2067-2068).
  2. **Stop/disk**: if `stopped("FIX")` or free disk < `MIN_FREE_GB` (default **40**, env `QWEN_MIN_FREE_GB`, line 68) -> stop starting work; `break` once `active` is empty, else sleep 15 (2069-2077). **The loop exits, it does not wait for disk to recover.**
  3. Engine: `engine_now()` (outside range); `parallel_local` = engine is luna and `LOCAL-QWEN` exists and `QWEN-PAUSED` does not (2078-2079). `opencode_free.ready()` adds a mode label.
  4. **Capacities** (2087-2141):
     - parallel_local: `capacities.luna = min(luna_cap("fix"), LUNA_WORKERS)`, 0 if `luna_paused_until()` or `LUNA-HOLD`. Qwen (Strata) capacity 1 unless `GPU-REQUEST` exists (then 0, and it answers the request via `answer_gpu_request_now`). Strata is started/stopped.
     - engine luna: waits 15 s if Qwen busy (2115-2117). Strata stopped (2118-2120). `capacities.luna` as above, 0 with a reason if paused or `LUNA-HOLD`, unless OpenCode is ready.
     - else (Qwen mode): waits 15 s if Luna busy (2132-2134); `capacities.qwen = 1`; reason if Strata not up.
     - `capacities.opencode` = sum of `opencode_free.sessions(m)` over DeepSeek models when `terra_priority.exclusive()`, else `opencode_free.workers()` (2142-2144).
  5. **Autoscale** (2147-2166): `autoscale.knobs()`, backlog = `len(qa/pending)`, `fixer_factor(backlog, k)` scales opencode and luna caps when factor < 1. RAM: `spare = available_ram_gb() - ram_floor(k)`; each of opencode/luna is limited by `spare // need` where `need` = `ram_free_model_gb` (opencode) and `ram_haiku_gb` or `ram_luna_gb` (luna) (2150-2161). Note: `fits` uses `extra` only when autoscale is disabled.
  6. **Wait reasons** (2168-2175): `available_ram_gb() < 3` -> 30 s wait (hard-coded 3 GB, 2168). Any `reason` string -> log once, sleep 30.
  7. **Feature gating** (2177-2188): `MULTI-SESSION.json` read (2182-2185). `feat_cap` = sum of `opencode_free.slot_range(m, "feature")` over feature models; `feat_active` = running opencode jobs whose slug starts `Q050-`.
  8. **Dispatch by engine, in order `opencode`, `qwen`, `luna`** (2189-2229). `slots = open_session_slots(capacities, active engines, engine)` = capacity minus running (2321-2322). Per slot, job chosen by:
     - `terra_priority.exclusive()`: `next_item(claimed, engine=...)`.
     - opencode with `BUGS-HOLD`: up to `hold_bug_slots()` bug slots get `next_urgent_item` then `next_item(allow_rework=True, features_ok=False, ..., past_hold=True)` (2200-2207).
     - luna with `LUNA-FIX-URGENT-ONLY` (`LUNA_URGENT_ONLY`, 756): `next_urgent_item` only (2210-2211).
     - else `next_item(claimed, allow_rework=True, features_ok="gated" or False, engine, bug_reworks_ok=...)` (2213-2221). `features_ok="gated"` for opencode only while `feat_active < feat_cap`. `bug_reworks_ok` is True for luna, for opencode when Luna capacity is 0 or urgent-only, and for qwen when not parallel_local.
     - `None` breaks the slot loop. Otherwise `active[pool.submit(run_job, job, rework_file, engine)]`.
  9. **Claude lanes** (2230-2295), gated by `FEATURES-ON` for normal lanes only (2234, 2264-2265):
     - Cap: `LANES.json max_concurrent` (default 99, 2241), counting open lanes (running or holding a unit; urgent-only lanes excluded, 2244-2245) and running sessions for non-urgent lanes (2268-2269).
     - **Urgent lanes** (`bug_queue.urgent_only`, 2250-2263): run even without FEATURES-ON, past the cap, the 40% brake and the RAM floor (comment 2231-2233). Only a real usage limit stops them (per comment; the code checks `select_available`).
     - **Normal lanes**: skip if running; `lane_groups.available` and slot checks (2271-2275); RAM: `autoscale.ram_starts(ram_claude_gb default 3.0) < 1` -> `break` (2277-2278). Then `next_claude_item`, `pin_selected`, `select_available`, `lane_quota_take`, submit (2279-2295).
  10. **Idle decision** (2296-2306): if nothing active and nothing started:
      - `next_item()` (default args) is not None -> sleep 30 and continue (2298-2300).
      - else, if no BUGS-HOLD, no pending QA, no rework: write `FIX-DRAINED` and break (2301-2304).
      - else sleep 120 (2305).
  11. Otherwise sleep 15 (2307).
- Shutdown: `pool.shutdown(wait=True)`, remove `fix.pid`, log (2308-2310).

Entry point (3253-3264): `fix` or `qa` acquires `ROOT/<cmd>.loop.lock` via flock (non-blocking) and runs the loop. `DISABLED` file exits with a message (3256-3257).

---

## 5. Config knobs and hold/flag files consulted in this range

### 5.1 Files in ROOT (presence or content)
| Name | Line(s) | Effect |
|---|---|---|
| `DISABLED` | 3256 | refuse to start fix/qa |
| `STOP`, `STOP-FIX`, `STOP-QA` | 251 via `stopped()`, 2069, 3142, 3244 | stop the loop (`stopped("FIX")` / `stopped("QA")`) |
| `FIX-DRAINED` | 2170, 2303, 3170 | written when the queue empties; QA breaks when set and nothing pending |
| `FIX.pid`, `qa.pid`, `fix.loop.lock` | 2055, 3131, 3259 | single-instance and status |
| `LOCAL-QWEN` | 2079, 3152 | enables local Qwen (parallel with Luna); also a QA fallback gate |
| `QWEN-PAUSED` | 2079, 3152 | disables the local-Qwen parallel mode |
| `LUNA-HOLD` | 2091, 2127 | Luna capacity 0 (research campaign) |
| `LUNA-FIX-URGENT-ONLY` | 756 (`LUNA_URGENT_ONLY`), 2196, 2210 | Luna takes urgent bugs only |
| `BUGS-HOLD` | 2200, 2301 | OpenCode bug slots limited to `hold_bug_slots()`; drained check suppressed |
| `FEATURES-ON` | 2234, 2264 | normal Claude lanes run only when present (urgent lanes ignore it) |
| `GPU-REQUEST`, `GPU-FREE` | 2045-2050, 2094-2109 | GPU handover with Clef (answered at once in Luna hours) |
| `WORKFLOW-MAINTENANCE` | 3147 | QA idles (5 s) while present |
| `CONTROL-FEEDBACK-READY.json` | 3133 | written at QA start |
| `REJECTIONS.jsonl`, `ACCEPTED.tsv`, `FEATURES-ACCEPTED.tsv`, `CI-ACCEPTED.tsv` | 2443, 3028, 3037 | append-only logs |
| `FIX-BASE` | 1693, 1889, 1966, 2468 | fix-line branch name for merge-base |
| `QA-FIX.json` | 2542-2569 | `enabled`, `max_lines` (40), `max_files` (3), `max_test_lines` (120), `max_test_files` (4), `max_commits` (2); enables ACCEPT-FIXED for Luna |
| `OPENCODE-FREE.json` | 1700, 1746 | configured free model list (exclusions) |
| `BUG-PREFER.json` | 1710, 1725 | preferred bug models |
| `MULTI-SESSION.json` | 2183 | per-model session slots (feature cap) |
| `LANES.json` | 2241 | `max_concurrent` (default 99); lane definitions (`claude_lanes()`) |
| `REPORT_DIR` constant | 66 | `docs/qwen-fixes-2026-10` relative to worktree |

### 5.2 Constants and env knobs
| Name | Default | Line | Effect |
|---|---|---|---|
| `MIN_FREE_GB` | 40 (env `QWEN_MIN_FREE_GB`) | 68 | disk floor for starting work; loop exits below it |
| `LUNA_WORKERS` | 16 (env `QWEN_LUNA_WORKERS`) | 71 | Luna fix cap and pool sizing |
| `QA_WORKERS` | 6 (env `QWEN_QA_WORKERS`) | 72 | Luna review cap |
| `FIX_TIMEOUT` | "150m" (env `QWEN_FIX_TIMEOUT`) | 90 | Qwen review timeout |
| `QWEN_EFFORT` | "high" (env `QWEN_EFFORT`) | 93 | Qwen review effort |
| `KEEP_ACCEPTED` | False (env `QWEN_KEEP_ACCEPTED_TREES=1`) | 95 | keep accepted worktrees |
| `FEATURE_MAX_ROUNDS` | 2 | 652 | feature rework budget (from round_base) |
| `SMALL_CONTEXT_MODELS` | "deepseek-v4.1-flash-free" | 653 | excluded from non-S feature units and bugs of size M/L |
| `adaptive.settings()["max_rounds"]` | outside range | 2004, 3046 | bug round budget |
| autoscale keys `ram_free_model_gb`, `ram_haiku_gb`, `ram_luna_gb`, `ram_claude_gb` (default 3.0), `enabled` | outside range | 2151-2159, 2277 | RAM admission |
| `HAIKU_QA_EFFORT` env | "high" | 2913 | Haiku reviewer effort |
| literal `3` GB | hard-coded | 2168 | minimum free RAM before a start |
| literal `15` min | hard-coded | 1847 | Claude infra pause |
| literal 96% reserve | in `reset_reserve` (outside) | 1858, 1866, 2930 | banked-reset reserve |
| literal `-j4` / `--timeout 600` / `--max-steps 250` | hard-coded | 1765, 2667, 2671, 2917 | build, test, Qwen step caps |
| review text caps | hard-coded | 2418 (400), 2505 (500), 2781 (14000 diff), 2784 (2500 report) | prompt truncation |
| sleeps | hard-coded | see section 6 | loop cadence |

---

## 6. Pitfalls visible in the code

### 6.1 Ticks that burn time without progress
- **2296-2300**: if `next_item()` (default args, so features and reworks are considered) returns an item but nothing could be started and nothing is active, the loop sleeps 30 s with no log line. If the selector keeps returning an item that the capacity/gating logic will never accept (for example a feature gated by `feat_cap` or a Claude-lane-only item), this repeats indefinitely. Whether this can happen is **unverified** (selector is outside range).
- **2305**: with `BUGS-HOLD` present, the loop never sets FIX-DRAINED and sleeps 120 s per tick forever. Intended, but it is an unbounded wait.
- **2116, 2133**: a 15 s `continue` while the other engine's job runs. The stop check at 2069 runs again at the top of the next tick, so the stop flag is seen within about 15 s; no defect, but the wait is a fixed sleep rather than an event.
- **2168-2175**: RAM < 3 GB sleeps 30 s per tick with no bound. Under a persistent memory user this never progresses.
- **Waits on `reason`** (2170-2175): the reason is logged only on change, so a long wait is silent.

### 6.2 Retries that never end
- **Limited QA reviews** (2928-2938): `os.utime` and return, with no counter. Each tick re-reviews the file once `luna_available()` is true again. If `note_luna_limit` ever returns False on a real usage-limit message, the same review repeats every 15 s and burns a session each time. **Unverified** how often this is reached.
- **Unfounded rejection, first pass** (2990-2995): returns without incrementing `qa_failures`. The second pass always resolves (ACCEPT-NOTE), so this is bounded in practice.
- **Build failure** (1675-1678): the rework file is not unlinked, and no state is written for the job. If the job came from a rework file, the same rework is picked again on the next tick, and `prepare_tree` runs again each time (the code comment at 2180-2181 says a tree takes 10-20 min to prepare; that figure is not re-measured here). Unless `workflow_runtime.build_failed` (outside range) parks it, this is a loop. **Unverified.**
- **Usage-limit paths without a rework write** (1882-1887, Luna): the job is raised as `LunaLimit` without persisting `job`. For a fresh item the queue selection re-finds it, which is the intent. For a batch, the companions' `batched` state (1667) is not cleaned up on that path (see 6.4).
- **Reserve pause** (1858-1874): the reserve check runs **after** `run_session`, so each pass launches a session before the pause is seen. If `next_item`/lane selection does not check `reset_reserve.paused` before dispatch (**unverified**, outside range), a paused provider costs one session launch per tick, plus `prepare_tree`.

### 6.3 Sticky pins and reserved state
- `claude_accounts.pin_selected(lane, job, rework_file)` runs before `select_available` (2253-2254, 2282-2283). If `select_available` returns False, the pin is written but the job is not started (2284 `continue`). The pin is persisted to the rework file (1757), so a unit can stay pinned to an account that is paused (**unverified** what `pin_selected` writes; the call shape is visible).
- Claude urgent lanes ignore the RAM gate and the cap (2250-2263). Intended, but a lane with `urgent_only` and repeated `select_available` success can run past the cap; the cap check at 2268-2269 is only applied to non-urgent lanes.

### 6.4 Reservations not released on some paths
- `batched` companion state (1666-1667) is removed only on: no-commit paths (2019-2020 for features, through bug_escalate for bugs), the batch trim at 1917-1919, or accept (3033-3036). On LunaLimit (1855, 1874, 1887) and FreeModelLimit (1837), and on `build-failed` (1675), the companions keep `batched`. Whether the selector treats `batched` as permanently taken is **unverified**.

### 6.5 Crash windows in the commit point
- **3025-3026 then 3029-3032**: `write_json(path, rec)` and `path.replace(qa/done/...)` happen before the `ACCEPTED.tsv` append and the state write. A crash between them leaves the record in `qa/done` with outcome `ACCEPT...` but no ACCEPTED row and state not `accepted`. Nothing re-queues it. The comment at 3023-3024 says the merge train's row is written before the state, but the code writes the qa/done move first.
- **Rework path** (3026, then 3050-3072): same window. After the rename, a crash before `rework/<s>.json` is written loses the rework, and the unit is gone from `qa/pending`.
- The same pattern applies to the claim: `rework_file.unlink()` (1925-1926) runs before the new `qa/pending` write (2001) and state (2002). A crash between them loses the unit.

### 6.6 Verdict and parse hazards
- **Fixer verdict regex** (1901): first match, not last. A word like `BLOCKED` in prose earlier in the report wins. It is only a hint, but it drives `report_stale` and the batch logic.
- **Reviewer verdict** (2854-2868): last fenced block only. A reviewer that writes a second JSON example after its verdict makes the example the verdict (or `None` if it is malformed), and the retry path then runs.
- **Verdict `None` on second failure** becomes QA-ERROR, which goes to escalation (3084 uses `(v or {})`). A single flaky reviewer can escalate a bug without any finding.
- **`qa_failures`** (2976-2977) is never reset. Two unrelated transient failures on one review file lead to QA-ERROR.
- **Verdict set not enforced per kind**: CONFIRM is accepted for fix kind (3027); ACCEPT is accepted for claim kind; REWORK for claim is routed to rework unchanged (3046) with the REWORK label.
- **Stray commit by a non-Luna reviewer** (2961-2962) is only dropped for Luna, and only when QA-FIX is enabled. Haiku and Qwen reviewers that commit are caught only by `moved` (2975), which retries without dropping the commit. The next review then starts from the moved HEAD.
- **Dropped ACCEPT-FIXED keeps `moved=False`** (2960), but `head_after` is unchanged, so the later logic is consistent. OK.

### 6.7 Unbounded or unclear budgets
- Feature rework budget `round_base + FEATURE_MAX_ROUNDS` (3046) uses `round_base` from the item. Bug budget uses `rnd < max_rounds` only. Because `bounce` jobs (1942, 1974) increment `round_base`, a precheck bounce on a feature moves the feature's budget as well. Unverified whether this is intended.
- Precheck and negctl bounces do not count as rounds in the bug path (`round` +1 but `round_base` +1 too, 1942, 1974). A bug can therefore cycle precheck -> commit -> precheck once per submission; each bounce is gated by `precheck_bounced` / `negctl_bounced`, so this is bounded at one bounce each.

### 6.8 Miscellaneous
- Python version: f-string at 1881 needs 3.12+ (nested same-quote `"LIMIT"`). **Unverified** interpreter.
- `ACCEPTED.tsv` title is not sanitised for tab or newline (3030-3031, 3038-3039).
- QA brief reads `plans/HANDOVER-2026-10-05.md` at import (2326) as `CHECKLIST`. A missing file breaks the brief text for every Luna review. Not guarded.
- `run_job` deletes the rework file on any driver error (2038-2039), so a rework can be lost on a transient exception after the session finished.
- `qa_one` deletes nothing when it returns on a limit or unusable verdict; `qa_guarded` re-queues only on exception.

---

## 7. Rust requirements

### 7.1 Must preserve (behaviour, not code)
1. **Attempt accounting**: usage-limit, free-limit, infra pause, reserve pause, and Claude pre-work failures do not spend a round. Only a completed session with a review path counts. (1828-1887, 2928-2938)
2. **Single writer per state transition**: record.json, state file, pending/rework/parked files, and ACCEPTED rows are written in a fixed order, and a crash-safe order matters. The current order has windows (6.5); the rewrite should close them with one atomic transaction or a journal.
3. **Exact verdict strings** in outcome, state and TSV (`ACCEPT`, `ACCEPT-NOTE`, `ACCEPT-FIXED`, `CONFIRM`, `REWORK`, `DISPUTE`, `REJECT`, `QA-ERROR`) and the state names (`accepted`, `rework`, `parked-<verdict>`, `in-qa`, `precheck`, `retry`, `no-result`, `batched`, `build-failed`, `running`, `driver-error`, `qa-driver-error`, `infrastructure-paused`, `reserve-paused`). Dashboards and merge-train readers depend on them (outside range).
4. **Evidence-gated rejections**: a REWORK/REJECT/DISPUTE needs at least one blocking entry with known category, `what`, and `file:line` or `EXIT/rc/ctest N` evidence. Unfounded rejections are accepted with notes on the second pass.
5. **Two-stage feature QA** (code, then feature), with `qa_stage` persisted.
6. **Reviewer ACCEPT-FIXED** is accepted only after the loop's own checks (size, no test weakening, no new skips, focused tests pass, red proof for bugs), else dropped and converted to REWORK/DISPUTE.
7. **Same-session resume** across rework, precheck and negctl bounces, per engine (OpenCode, Luna, Claude) and model.
8. **Pre-submit and negative-control checks** run before review; a failed check goes back to the same session once.

### 7.2 May be simplified
- The three nearly identical "write resume from session file" blocks (1947-1954, 1983-1990, 3051-3070) collapse to one function `resume_from_run_dir(run_dir, engine)`.
- The two QA verdict paths (`qa_brief` bug vs feature, and `qa_brief_qwen`) can share a `ReviewBrief` builder with per-reviewer rendering.
- The dispatch loop's per-engine special cases (`opencode` / `qwen` / `luna` / `claude` urgent) can become one `Admission` policy per lane with a capacity and a predicate.
- The `qa_failures` and `qa_unfounded` counters can be one `ReviewAttempts { failures, unfounded_seen }` struct.
- The 15 s / 30 s / 60 s / 120 s sleeps can become one event-driven wakeup (`tokio::sync::Notify` or a channel) with a 15 s fallback poll.

### 7.3 Proposed Rust types

```rust
/// Work item from the queue (fields used in this range).
pub struct Job {
    pub item: WorkItem,            // cluster, title, size, kind, batch, integration, ci_source_sha, ...
    pub round: u32,
    pub round_base: u32,           // feature budget base; bumped by precheck/negctl bounces
    pub notes: String,
    pub resume: Option<Resume>,
    pub lane: Option<String>,      // Claude lane name
    pub claude_account: Option<String>,
    pub reserve_resume_dirty: bool,
    pub precheck_bounced: bool,
    pub negctl_bounced: bool,
    pub account_failovers: Vec<String>,
}

pub struct Resume {
    pub engine: EngineKind,        // Claude | Luna | OpenCode
    pub session: String,
    pub model: String,
    pub account: Option<String>,
    pub effort: Option<String>,
}

pub enum EngineKind { Claude, Luna, OpenCode, Qwen }

pub enum Kind { Bug, Fix, Claim, Feature }   // record.kind: "fix" | "claim" | "feature"

/// Written to runs/<slug>.r<round>/record.json and qa/pending/<slug>.r<round>.json.
pub struct RunRecord {
    pub cluster: String,
    pub round: u32,
    pub kind: Kind,
    pub engine: EngineKind,
    pub lane: Option<String>,
    pub model: String,
    pub harness: String,
    pub worktree: PathBuf,
    pub branch: String,
    pub head_before: String,
    pub head_after: String,
    pub commits: Vec<String>,      // "<sha> <subject>"
    pub files: Vec<String>,
    pub rc: i32,
    pub qwen_verdict: Option<String>,   // fixer's first-match verdict
    pub report_stale: bool,
    pub outcome: Outcome,
    pub negctl: Option<NegctlResult>,
    pub batch_verdicts: BTreeMap<String, String>,
    pub qa: Option<QaResult>,
    pub qa_stage: QaStage,         // Code | Feature (features only)
    pub qa_failures: u8,
    pub qa_driver_errors: u8,
    pub qa_unfounded: Option<UnfoundedMark>,
    pub started: String,
    pub finished: Option<String>,
}

pub enum Outcome {
    Batched, Running, BuildFailed, InfrastructurePaused, ReservePaused,
    Precheck, InQa, Retry, NoResult, DriverError,
    QaDriverError, Accepted, Rework, ParkedVerdict(Verdict), Escalated,
}

/// Parsed from the last fenced JSON block of a review.
pub enum Verdict { Accept, AcceptNote, AcceptFixed, Confirm, Rework, Dispute, Reject, QaError }

pub struct ReviewVerdict {
    pub verdict: Verdict,
    pub summary: String,
    pub blocking: Vec<Blocking>,        // founded only, after founded_rejection()
    pub dropped: Vec<Blocking>,         // invalid entries, kept for REJECTIONS.jsonl
    pub notes: Vec<String>,
    pub rework_instructions: String,
    pub fix_commit: Option<String>,
    pub focused_tests: Vec<String>,
    pub fix_summary: Option<String>,
}

pub struct Blocking {
    pub category: BlockCategory,
    pub what: String,
    pub evidence: String,               // must match file:line or EXIT/rc/ctest N
}

pub enum BlockCategory {
    NotFixed, Regression, CrashOrDataLoss, Realtime, CiCompile,
    TestProvesNothing, WeakenedCheck, NewGateItem, MissingPath,
    OutOfScope, BugExists, WrongApproach,
}

/// Control flow: non-attempt exits from run_job.
pub enum RunStop {
    UsageLimit { lane_or_engine: String, until: DateTime<Local> },   // LunaLimit
    FreeModelLimit,                                                  // FreeModelLimit
    DriverError(String),                                             // parked, rework deleted
}

/// One line of ACCEPTED.tsv / CI-ACCEPTED.tsv / FEATURES-ACCEPTED.tsv.
pub struct AcceptedRow {
    pub cluster: String,
    pub branch: String,
    pub head12: String,
    pub verdict: Verdict,
    pub title: String,                  // sanitise tabs/newlines
    pub reviewer: String,               // "reviewed-by:<reviewer>"
    pub batch_note: Option<(String, String)>,  // (main cluster, batch verdict)
}
```

### 7.4 Rust-side invariants to enforce (missing or implicit in Python)
- Commit point is one transaction: rename to done, append accepted row, write state, unlink rework. Use a write-ahead journal or a single SQLite transaction.
- `RunStop::UsageLimit` never increments the round counter; `RunStop::FreeModelLimit` likewise.
- `Verdict::QaError` is never produced without two recorded attempts; a `ReviewAttempts` struct makes that explicit.
- Build failure must have a bounded retry or park (6.2).
- `batched` reservations are released on every exit path, including limits and build failure (6.4).
- Verdict parse: last block only, case-insensitive, no fallback.

Unverified items (outside range, named only): `workflow_runtime.run/selector/build_failed/session_started/capture_luna`, `next_item` / `next_claude_item` internals, `bug_escalate` (807), `prepare_tree` (1119), `run_session` (1605), `session_command` (1568), `fix_brief` (1377), `control_feedback.acceptance_guard`, `claude_accounts.*`, `reset_reserve.paused`, `note_luna_limit` (155), `paused_until_in` (187), `lane_groups.*`, `autoscale.*`, `review_diversity.reviewer_ok`, `submit_check.check`, `negctl.prove`, `workflow_evidence.*`, `issue_ledger.*`, `train_ci.queue_verified_repair`, `features_queue.py`, `benchmark.py`.
