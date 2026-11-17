# R0 inventory: UnitStatus, LaneRole, UnitKind and the helper predicates

Date: 2026-11-16. Read-only packet for the config-defined roles and pipeline steps in `spec/DESIGN-ROLES.md` (sections 1, 3 Rules, 4.3, 11). No code was changed.

## Scope and method

- Scope: every `.rs` file under `crates/*/src` and `crates/*/tests`, plus `gui/src`. `examples/`, `spec/`, `OPERATIONS.md` and the root `ui/` folder are not inventoried.
- Searches (all `--include='*.rs'`): `UnitStatus::`, `LaneRole`, `LaneKind`, `UnitKind`, `.role`, `role ==`, the four helper predicates, every double-quoted and single-quoted status name from the brief, bare type mentions, and status-write calls (`set_status`, `claim_unit`, `units_with_status`). Raw hit logs are in `target/worker-logs/`.
- Grep totals: 410 hit lines under `crates/*/src` and `gui/src` (of which 61 are in `kads-core/src/model.rs`, the enum and predicate definitions), and 380 under `crates/*/tests`.
- Rows, not raw lines: a row groups the hit lines that share one behaviour in one file (line lists are given). Pure `use` lines are grouped into one `definition` row per file. Test-fixture counts are raw grep lines.
- `#[cfg(test)]` modules inside `src` files are counted as test-fixture, not as code: `kads-core/src/model.rs` from line 286, `config/mod.rs` from 283, `config/validate.rs` from 638, `records.rs` from 293, `kads-stages/src/digest.rs` from 254, `gui/src/data.rs` from 322.
- Hit classes: **A** = a UnitStatus variant or its string; **B** = LaneRole or a lane/session role; **C** = UnitKind or LaneKind (a branch on kind); **D** = a helper predicate; **E** = other (config knob, session-outcome string, prompt text, report key).
- Categories as requested, plus three extras needed to cover the rest: **definition** (type, predicate or import lines), **persistence** (stored or serialised role, kind or status names) and **config** (config defaults and validation). These extras are not in the brief's list.

## 1. Summary: rows per crate x category

| crate | engine-transition | selection | gate/occupancy | explain/UI | import/legacy | metrics | train | persistence | config | definition | test-fixture | rows | grep lines (src / tests) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| kads-core | 5 | 1 | 2 | - | - | - | - | 2 | 6 | 8 | 24 | 24 | 99 / 4 |
| kads-dispatch | - | 6 | 19 | 13 | - | 1 | - | 1 | - | 2 | 99 | 42 | 62 / 99 |
| kads-job | 53 | 2 | 1 | 5 | - | - | - | 10 | - | 3 | 92 | 74 | 90 / 92 |
| kads-cli | 4 | - | 2 | 8 | 22 | 1 | - | 1 | 1 | 4 | 46 | 43 | 92 / 46 |
| kads-stages | - | - | - | - | - | 11 | - | - | - | 2 | 34 | 13 | 16 / 32 |
| kads-train | - | - | - | - | - | 1 | 11 | - | - | 1 | 55 | 13 | 18 / 55 |
| kads-ui | - | - | - | 4 | - | 7 | - | - | - | - | 11 | 11 | 26 / 11 |
| kads-store | 2 | - | - | - | - | - | - | 3 | - | - | 32 | 5 | 1 / 32 |
| kads-adapters | - | - | - | - | - | - | - | 1 | - | - | 6 | 1 | 2 / 6 |
| kads-quota | - | - | - | - | - | - | - | - | - | - | 3 | 0 | 0 / 3 |
| gui | - | - | - | 2 | - | - | - | - | - | - | 2 | 2 | 4 / 0 |
| **total** | **64** | **9** | **24** | **32** | **22** | **21** | **11** | **18** | **7** | **20** | **404** | **228** | **410 / 380** |

Test-fixture column counts raw grep lines (tests dirs plus in-source test modules). All other columns count rows. `kads-quota` has no `src` hits; its 3 test lines are in `tests/quota.rs`. `kads-adapters` `src` hits are `types.rs` only.

## 2. Distinct behaviours encoded

1. **Fix lanes take Queued, Rework, Retry, Precheck** (`is_fix_dispatchable`). The same four are the claim set for fix sessions (`run.rs:36-42`) and diagnostics (`diagnose.rs:28-34`), and the digest's QUEUED list (`digest.rs:26`).
2. **Review lanes take InQa and FeatureVerify** (`awaiting_review`). A review may start only from those two (`review_job.rs:91`).
3. **Fix claim sets Fixing; a diagnostic claims the same states** when `data.needs_diagnostic` is set (`diagnose.rs:88-94`).
4. **Fix-session outcome table.** Commit gives InQa (`run.rs:526`). No commit gives Retry while `round+1 < max`, else escalate (`run.rs:464-478`). A negctl or submit bounce gives Precheck (`run.rs:511-554`). Driver error gives DriverError. Budget gives Exhausted. A worktree failure gives BlockedBuild (`run.rs:182-222`). Diagnostic-needed sets a flag and restores the prior state.
5. **Review decision table.** Accept gives Accepted and a TSV export (`review_job.rs:497-554`). Rework gives Rework on the same lane with round+1 (`review_job.rs:557-586`). Escalate goes to the ladder. A code-stage feature accept goes to FeatureVerify when `two_stage_features` (`review.rs:390`). An unfounded rejection is retried once. A REJECT with founded evidence escalates ("never reworked", `review.rs:362-368`).
6. **Two-stage feature review.** The stage comes from `unit.kind` plus `data.qa_stage` (`review_job.rs:734-746`), so FeatureCode and FeatureVerify differ only by that data field.
7. **Verdict vocabulary depends on ReviewKind.** Claim allows Confirm, Dispute and optionally AcceptFixed. Fix, FeatureCode and FeatureVerify allow Accept, AcceptNote, optionally AcceptFixed, Rework and Reject (`review.rs:83-111`). The prompt verdict words and the agent verdict check repeat this by kind (`brief.rs:84-87`, `checks.rs:410-415`).
8. **Round cap differs by unit kind.** `feature_max_rounds` and `max_rounds_bug` (both default 2) apply to no-commit retries (`run.rs:464-468`) and review rounds (`review_job.rs:412-416`).
9. **Escalation ladder is chosen by kind.** `ladder.feature` for features, `ladder.bug` otherwise. A rung of `human` gives HumanQueue and a notify. `defer` gives Deferred. A tier gives Queued with that tier and escalation_level+1 (`escalate.rs:32-92`).
10. **Export file is chosen by kind and ci.** Feature gives FEATURES-ACCEPTED.tsv, ci gives CI-ACCEPTED.tsv, else ACCEPTED.tsv (`review_job.rs:767-775`). Import reads the same names (`import.rs:44-54`, `1178-1181`).
11. **Branch name is chosen by kind.** Feature, Port, else the bug pattern (`run.rs:706-714`).
12. **Slot occupancy counts review holds** when `holds_slot_in_review = true`. Units in InQa, Reviewing or FeatureVerify count against `slot_group` (`engine.rs:373-424`) and `max_open` (`engine.rs:426-441`). The doctor warns that this serialises the group (`doctor.rs:485-504`).
13. **Global caps.** Fix sessions are capped by `max_concurrent` minus `reserved` slots per LaneKind (`engine.rs:459-504`). Reviews are capped by `max_reviews` (`engine.rs:506-516`).
14. **Review backlog throttles fix starts.** The count of awaiting_review units feeds the fixer autoscale factor (`engine.rs:521-531`).
15. **`max_new_units` never blocks a lane's own work.** Units the lane already holds in a rework-class state or Queued are exempt (`engine.rs:443-455`).
16. **Selection classes.** Own = Queued or rework-class held by this lane. Unowned = Rework or Retry with another or no lane. Queued = Queued with no lane (`engine.rs:1011-1023`). `is_rework_class` = Rework, Retry, Precheck (`engine.rs:992-994`).
17. **Dependencies are met only by Integrated** (or all split children Integrated) (`engine.rs:1028-1040`).
18. **Feature lanes are off when `policy.features_on` is false** (`engine.rs:313-318`).
19. **Lane role routes the session.** Dispatch picks select_fix or select_review by role (`engine.rs:199`). The supervisor routes Review to `run_review`, else the fix path (`supervisor.rs:678`). `needs_diagnostic` is a data flag, not a status (`supervisor.rs:695-700`).
20. **Merge train state changes.** Promote gives Integrated. Deferred units are requeued at level 1. PortPending and IntegrationRequest block the branch merge (`train.rs:441-454`, `507-509`). A port request reopens a final port unit (`port.rs:46-51`). A failing train test creates a TestFix unit (`train.rs:738`).
21. **Autopilot.** BlockedBuild is revived to Queued within the revive budget once the base moves. BlockedDiagnostic is retried after the window unless the reason contains blocked or split (`autopilot.rs:95-171`). The stall alert counts Queued units (`autopilot.rs:203`).
22. **Hold and release.** `ledger::hold` accepts only BlockedBuild, BlockedDiagnostic, Exhausted and Held. A blocked unit is released to Queued once when its base stamp changes (`ledger.rs:334-384`). An approved diagnostic checkpoint gives Queued (`diagnose.rs:332-338`).
23. **Legacy import maps strings to states and kinds.** queue_status, outcome and feature status strings map to UnitStatus (`import.rs:599-632`, `707-730`, `850-873`). Kind is inferred: Feature from acceptance, a feature lane or the record kind; Claim; Port from the id; else Bug (`import.rs:792-816`). Tier and pct are set for features only (`import.rs:1016`, `1046`, `1077`).
24. **Operator can force any state.** `unit set-status` parses any UnitStatus and writes it with no transition check (`ops_cmds.rs:768-790`).
25. **Config expressions can read the strings.** `unit.status`, `lane.role`, and the queue `ready` and `review` counts are exposed to the `expr` language (`expr_ctx.rs:56`, `90-91`, `103`). Policy scopes match on LaneKind and LaneRole (`config/policy.rs:161-200`).
26. **Explain and UI repeat the engine's predicates.** `take_refusal`, `no_taker_reasons` and `status_note` restate the role and state rules (`explain.rs:251-376`). The health panel counts lanes per role (`viewmodel.rs:454-465`). The progress and queue counts use is_done and is_final (`viewmodel.rs:519-531`).
27. **Metrics read the same sets.** The digest QUEUED and ESCALATED lists (`digest.rs:23-26`). Benchmark counts Fix implementation sessions (`benchmark.rs:207-209`).

## 3. Helper predicates: call sites (category D)

| predicate | non-definition call sites | where |
|---|---|---|
| `is_fix_dispatchable` | 6 | explain.rs (3), engine.rs (1), expr_ctx.rs (1), doctor.rs (1) |
| `awaiting_review` | 7 | explain.rs (3), engine.rs (2), viewmodel.rs (1), expr_ctx.rs (1) |
| `is_running` | **0** | defined in model.rs:90, never called |
| `is_final` | 3 | viewmodel.rs (1), port.rs (1), model.rs (is_open, 1) |
| `is_open` | 2 | viewmodel.rs (2) |

The fix and review sets are also written out as literal lists in run.rs, diagnose.rs, digest.rs and engine.rs (`is_rework_class`, `class_of`), so changing a predicate does not change those lists.

## 4. UnitStatus variants: where they are set (non-test code, outside explain.rs)

| state | set by | read by |
|---|---|---|
| Queued | records.rs:78, run/diagnose/ledger/autopilot/train/port/escalate (rung), import | fix/diagnose claim, dispatch, metrics |
| Fixing | run.rs:129, diagnose.rs:92 (claim_unit) | guards in run.rs:149, diagnose.rs:111 |
| InQa | run.rs:526 | review_job.rs:91, engine review sets |
| Reviewing | review_job.rs:98 | review_job.rs:116, engine review_for |
| FeatureVerify | review_job.rs:490 | review_job.rs:91, engine review sets |
| Rework | review_job.rs:581; import | selection classes |
| Retry | run.rs:473 | selection classes |
| Precheck | run.rs:554 | selection classes |
| Accepted | review_job.rs:508; import | import, viewmodel is_done |
| Integrated | train.rs:441; import | dep_met, viewmodel is_done |
| Deferred | escalate.rs:85; import | train.rs:443 requeue |
| HumanQueue | escalate.rs:82 | escalate notify |
| BlockedBuild | run.rs:218; ledger hold; import | autopilot.rs:95, ledger gate |
| BlockedDiagnostic | diagnose.rs:391; ledger hold; import | autopilot.rs:146, ledger gate |
| Exhausted | run.rs:182; diagnose.rs:143; import | ledger gate |
| DriverError | run.rs:542; import | is_final |
| PortPending | port.rs:81; train.rs:715 | train.rs:507 |
| Waiting | import (unknown or deferred-by-data) | doctor.rs:396 |
| Held | import only; ledger.rs:334 allows it | viewmodel.rs:699 |
| Parked | import only | explain only |
| Escalated | import only (escalate.rs uses HumanQueue, Deferred, Queued) | digest ESCALATED list |
| NoResult | import only | is_final |
| FrontierExhausted | import only | explain only |
| IntegrationRequest | nothing sets it | train.rs:507 |
| **Negctl** | **nothing sets it** | is_running (itself uncalled) |
| **Integrating** | **nothing sets it** | is_open only |
| **BuildFailed** | **nothing sets it** (import maps build-failed to BlockedBuild) | explain only |
| **Dropped** | **nothing sets it**; reachable via operator set-status | is_final, explain |

Bold rows are reachable only through the operator command or not at all. Any new engine should not assume these states occur.

## 5. Detailed hits by crate

Class legend: A status, B role, C kind, D predicate, E other. Category legend: see Scope and method. Path is relative to the zene-queue root.

### kads-core

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-core/src/model.rs:34-43` | `string_enum UnitKind (7 variants)` | closed unit-kind set | definition | C |
| `crates/kads-core/src/model.rs:48-77` | `string_enum UnitStatus (28 variants)` | closed status set; strings match the Python pipeline | definition | A |
| `crates/kads-core/src/model.rs:82-84` | `is_fix_dispatchable = Queued\|Rework\|Retry\|Precheck` | states a fix lane may start a session on | definition | D |
| `crates/kads-core/src/model.rs:86-88` | `awaiting_review = InQa\|FeatureVerify` | states a review lane may take | definition | D |
| `crates/kads-core/src/model.rs:90-92` | `is_running = Fixing\|Reviewing\|Negctl` | a session is on the unit now | definition | D |
| `crates/kads-core/src/model.rs:94-102` | `is_final = Integrated\|DriverError\|NoResult\|Dropped` | terminal states | definition | D |
| `crates/kads-core/src/model.rs:104-106` | `is_open = !is_final && !Accepted && !Integrating` | work still owed (ladder counts, drain) | definition | D |
| `crates/kads-core/src/model.rs:111-117,121-131` | `LaneKind enum + accepts(): Bug->Bug\|Claim\|TestFix, Feature->Feature, Integration->Port\|Integration\|Doctor, Ci->ci flag` | which unit kinds a lane takes | selection | C |
| `crates/kads-core/src/model.rs:136-139` | `LaneRole {Fix, Review}` | lane role enum | definition | B |
| `crates/kads-core/src/records.rs:11,266` | `pub kind: UnitKind on Unit and AcceptedRow` | kind persisted with unit and accepted row | persistence | C |
| `crates/kads-core/src/records.rs:73-80` | `Unit::new sets status: Queued` | every new unit starts Queued | engine-transition | A |
| `crates/kads-core/src/records.rs:135` | `SessionRecord.role: LaneRole` | session role persisted | persistence | B |
| `crates/kads-core/src/config/lanes.rs:20-22` | `Lane.kind: LaneKind, Lane.role: LaneRole` | lane kind/role fields (legacy shorthand) | config | B |
| `crates/kads-core/src/config/lanes.rs:58-59,109-114` | `defaults kind=Any, role=Fix; serde fns any_kind/fix_role` | a lane with no role is a Fix lane | config | B |
| `crates/kads-core/src/config/lanes.rs:34,65` | `holds_slot_in_review field, default false` | lane's review holds count against slot occupancy | gate/occupancy | E |
| `crates/kads-core/src/config/policy.rs:25-26,37-38` | `max_rounds_bug, feature_max_rounds, both default 2` | rework round cap chosen by unit kind | engine-transition | C |
| `crates/kads-core/src/config/policy.rs:74,84` | `review.two_stage_features default true` | feature code accept routes to a verify stage | engine-transition | C |
| `crates/kads-core/src/config/policy.rs:76,86` | `review.small_fix (default SmallFix)` | accept-fixed / small-fix accept path | engine-transition | E |
| `crates/kads-core/src/config/policy.rs:161-167,174-175,196-200` | `policy Scope.kinds / Scope.roles and LaneView.kind / .role` | policy applies to lanes matched by kind or role | gate/occupancy | B |
| `crates/kads-core/src/config/tiers.rs:19-20,39-40` | `Tier.kind, serde default feature_kind() = Feature` | tier belongs to a unit kind (default feature) | config | C |
| `crates/kads-core/src/config/tiers.rs:33-36` | `Ladders { feature, bug, doctor }` | escalation ladder per unit kind | engine-transition | C |
| `crates/kads-core/src/config/validate.rs:237-239` | `UnitKind::from_str(kind) for slots_by_kind keys` | config accepts only known kind names | config | C |
| `crates/kads-core/src/config/validate.rs:384-389` | `ladder rungs checked per kind (feature/bug/doctor); human and defer allowed` | config validates escalation terminal rungs | config | C |
| `crates/kads-core/src/config/validate.rs:522-523` | `LaneKind::from_str(key)` | config validates lane-kind keys in policy | config | C |

### kads-dispatch

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-dispatch/src/engine.rs:13` | `use LaneKind, LaneRole, UnitStatus` | import line | definition | E |
| `crates/kads-dispatch/src/engine.rs:49,218` | `Start.role = lane.role` | a planned start records the lane role | persistence | B |
| `crates/kads-dispatch/src/engine.rs:104-106` | `Class::label own-rework / unowned-rework / queued` | candidate class names in explain output | explain/UI | A |
| `crates/kads-dispatch/src/engine.rs:199-203` | `if lane.role == Fix select_fix else select_review` | role chooses the selection path | selection | B |
| `crates/kads-dispatch/src/engine.rs:313-318` | `gate_policy_hold: lane.kind == Feature && !features_on blocks` | feature lanes gated by policy flag | gate/occupancy | C |
| `crates/kads-dispatch/src/engine.rs:373-424` | `gate_slot_group: occupancy of other lane incl. review_for when holds_slot_in_review` | a unit under review serialises a slot group | gate/occupancy | A |
| `crates/kads-dispatch/src/engine.rs:426-441` | `gate_max_open: occupancy vs max_open; review units added when holds_slot_in_review` | lane open-unit cap counts review holds | gate/occupancy | B |
| `crates/kads-dispatch/src/engine.rs:443-455` | `max_new_units gate: class_of(lane,u)==Own exempts the cap` | new-unit cap never blocks a lane's own rework/queued units | gate/occupancy | A |
| `crates/kads-dispatch/src/engine.rs:459-466` | `gate_global_cap Fix: count_role(Fix) >= max_concurrent` | global fix-session cap | gate/occupancy | B |
| `crates/kads-dispatch/src/engine.rs:472-504` | `gate_global_cap Fix: reserved per LaneKind minus fix_of_kind()` | slots reserved for other lane kinds | gate/occupancy | C |
| `crates/kads-dispatch/src/engine.rs:506-516` | `gate_global_cap Review: count_role(Review) >= max_reviews` | global review cap | gate/occupancy | B |
| `crates/kads-dispatch/src/engine.rs:521-531` | `gate_review_backlog: role!=Fix skip; backlog = count(awaiting_review); cap = scale(max, fixer_factor)` | fix starts throttled by review backlog | gate/occupancy | B |
| `crates/kads-dispatch/src/engine.rs:855-870` | `gate_queue_has_work: lane.role == Review message "review queue has N awaiting review"` | explains empty queue per role | explain/UI | B |
| `crates/kads-dispatch/src/engine.rs:947-953` | `review_for: lane match && status InQa\|Reviewing\|FeatureVerify` | units a lane holds through review (occupancy input) | gate/occupancy | A |
| `crates/kads-dispatch/src/engine.rs:958-962` | `occupancy(): running + review_for if holds_slot_in_review` | slots a lane occupies | gate/occupancy | E |
| `crates/kads-dispatch/src/engine.rs:965-968` | `count_role(role): running + planned sessions with role` | global role counts | gate/occupancy | B |
| `crates/kads-dispatch/src/engine.rs:971-986` | `fix_of_kind: Fix sessions whose lane has kind K` | per-kind fix slot accounting | gate/occupancy | C |
| `crates/kads-dispatch/src/engine.rs:992-994` | `is_rework_class = Rework\|Retry\|Precheck` | rework-class states | selection | A |
| `crates/kads-dispatch/src/engine.rs:1011-1023` | `class_of: Own = Queued or rework-class held by this lane; Unowned = Rework\|Retry (other/no lane); Queued = Queued with no lane` | candidate classes for fix selection | selection | A |
| `crates/kads-dispatch/src/engine.rs:1028-1040` | `dep_met: dep Integrated, or all split children Integrated` | dependency satisfied only by Integrated | selection | A |
| `crates/kads-dispatch/src/engine.rs:1061-1070` | `select_fix: skip unless is_fix_dispatchable` | fix pick filter | selection | D |
| `crates/kads-dispatch/src/engine.rs:1133-1139` | `select_review: skip unless awaiting_review` | review pick filter | selection | D |
| `crates/kads-dispatch/src/explain.rs:11` | `use LaneKind, LaneRole, UnitStatus` | import line | definition | E |
| `crates/kads-dispatch/src/explain.rs:158-163` | `unit detail prints status, status_reason and status_note` | explain output | explain/UI | A |
| `crates/kads-dispatch/src/explain.rs:196-198` | `depends_on prints dependency status` | explain output | explain/UI | A |
| `crates/kads-dispatch/src/explain.rs:205-216` | `no-taker path: is_fix_dispatchable && !fix_serves warns about tier with no lane` | explain why a unit has no lane | explain/UI | D |
| `crates/kads-dispatch/src/explain.rs:212` | `any enabled l.role == Fix serving tier` | explain check | explain/UI | B |
| `crates/kads-dispatch/src/explain.rs:253-265` | `take_refusal: Review needs awaiting_review; Fix needs is_fix_dispatchable` | why a lane refused a unit (mirrors engine selection) | explain/UI | B |
| `crates/kads-dispatch/src/explain.rs:304-311` | `no_taker_reasons: role from awaiting_review / is_fix_dispatchable; enabled lanes of role` | explain which lanes could take a unit | explain/UI | D |
| `crates/kads-dispatch/src/explain.rs:328` | `disabled lane with l.role == role and kind accepts` | explain disabled candidates | explain/UI | B |
| `crates/kads-dispatch/src/explain.rs:359-376` | `status_note: text for every UnitStatus variant (dispatchable, running, waiting for review, held, stopped)` | explain what each state waits for | explain/UI | A |
| `crates/kads-dispatch/src/explain.rs:476-478` | `review_of_lane: status InQa\|Reviewing\|FeatureVerify` | explain lane review holds (duplicate of engine review_for) | gate/occupancy | A |
| `crates/kads-dispatch/src/explain.rs:488-500` | `fix and review session counts per lane kind` | explain occupancy by kind | explain/UI | B |
| `crates/kads-dispatch/src/explain.rs:505` | `backlog = count(awaiting_review)` | explain review backlog | explain/UI | D |
| `crates/kads-dispatch/src/explain.rs:529-537` | `held_in_review = review_of_lane; occupancy adds it if holds_slot_in_review` | slot table occupancy column | gate/occupancy | E |
| `crates/kads-dispatch/src/explain.rs:565-572` | `review occupancy only if lane.holds_slot_in_review` | lane detail occupancy | gate/occupancy | E |
| `crates/kads-dispatch/src/explain.rs:605` | `text "in review (holds_slot_in_review=true)"` | explain text | explain/UI | E |
| `crates/kads-dispatch/src/explain.rs:683` | `by_status counts per UnitStatus string` | world summary metric | metrics | A |
| `crates/kads-dispatch/src/expr_ctx.rs:56` | `lane_value "role" = lane.role.as_str()` | config expressions can test lane role | gate/occupancy | B |
| `crates/kads-dispatch/src/expr_ctx.rs:90-91` | `queue_value "ready" = is_fix_dispatchable count, "review" = awaiting_review count` | config expressions can read queue counts | gate/occupancy | D |
| `crates/kads-dispatch/src/expr_ctx.rs:103` | `unit_value "status" = u.status.as_str()` | config expressions can test unit.status strings | gate/occupancy | A |
| `crates/kads-dispatch/src/expr_ctx.rs:161` | `lane_view role: lane.role` | policy scope match input | gate/occupancy | B |

### kads-job

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-job/src/run.rs:36-42` | `CLAIMABLE = Queued\|Rework\|Retry\|Precheck` | fix session may claim these states | selection | A |
| `crates/kads-job/src/run.rs:129-130` | `claim_unit(..., CLAIMABLE, Fixing); false -> ClaimLost` | fix start: state move to Fixing | engine-transition | A |
| `crates/kads-job/src/run.rs:149` | `check unit still Fixing` | guard before writing outcome | engine-transition | A |
| `crates/kads-job/src/run.rs:182-186` | `Gate::Exhausted -> hold Exhausted` | budget spent stops the unit | engine-transition | A |
| `crates/kads-job/src/run.rs:189-199` | `Gate::Blocked restores prev.status; Gate::Diagnostic sets needs_diagnostic and restores` | budget/diagnostic gate routes unit | engine-transition | A |
| `crates/kads-job/src/run.rs:218-222` | `worktree failure -> hold BlockedBuild` | build blocked until fix base moves | engine-transition | A |
| `crates/kads-job/src/run.rs:267,312` | `SessionRequest role: LaneRole::Fix` | fix session carries role Fix | persistence | B |
| `crates/kads-job/src/run.rs:342` | `finish_session(..., "driver-error")` | session outcome string (not a UnitStatus) | engine-transition | E |
| `crates/kads-job/src/run.rs:464-478` | `no commit: max = feature_max_rounds or max_rounds_bug by kind; round+1<max -> Retry else escalate` | no-commit retry budget differs by kind | engine-transition | C |
| `crates/kads-job/src/run.rs:511-522` | `negctl NotProven -> bounce("negctl") -> Precheck` | negative control bounces to Precheck | engine-transition | A |
| `crates/kads-job/src/run.rs:526-527` | `commit -> set_status InQa, FixOutcome::InQa` | fix commit hands unit to review | engine-transition | A |
| `crates/kads-job/src/run.rs:541-542` | `driver failure -> finish driver-error and set DriverError` | driver failure is terminal | engine-transition | A |
| `crates/kads-job/src/run.rs:554` | `bounce -> set_status Precheck` | submit/negctl bounce back to fix lane | engine-transition | A |
| `crates/kads-job/src/run.rs:560-566` | `restore: lane and prev.status put back` | infra failure leaves state unchanged | engine-transition | A |
| `crates/kads-job/src/run.rs:706-714` | `branch_for: Feature->branches.feature, Port->branches.port, else branches.bug` | branch name by kind | engine-transition | C |
| `crates/kads-job/src/run.rs:791` | `Outcome::DriverError -> "driver-error"` | outcome name mapping | engine-transition | E |
| `crates/kads-job/src/diagnose.rs:28-34` | `CLAIMABLE = Queued\|Rework\|Retry\|Precheck` | diagnostic may claim the same four states | selection | A |
| `crates/kads-job/src/diagnose.rs:88-94` | `needs_diagnostic flag required; claim_unit to Fixing` | diagnostic session is a fix-state claim | engine-transition | A |
| `crates/kads-job/src/diagnose.rs:111` | `check status == Fixing` | guard | engine-transition | A |
| `crates/kads-job/src/diagnose.rs:141-144` | `diagnostic budget spent -> hold Exhausted` | budget stop | engine-transition | A |
| `crates/kads-job/src/diagnose.rs:182,216` | `SessionRequest role: LaneRole::Fix` | diagnostic session carries role Fix | persistence | B |
| `crates/kads-job/src/diagnose.rs:246-290` | `driver error -> finish_session and ledger "driver-error"` | session outcome string | engine-transition | E |
| `crates/kads-job/src/diagnose.rs:332-338` | `approved checkpoint -> set_status Queued` | diagnostic approved, implementation resumes | engine-transition | A |
| `crates/kads-job/src/diagnose.rs:364-366` | `decision "retry" parses a DiagnosticPlan; other decisions stop` | diagnostic decision string drives next state | engine-transition | E |
| `crates/kads-job/src/diagnose.rs:391` | `hold -> BlockedDiagnostic` | diagnostic could not decide; human or autopilot | engine-transition | A |
| `crates/kads-job/src/diagnose.rs:518-521` | `prompt text names decisions retry / blocked / split` | prompt contract for diagnostic | explain/UI | E |
| `crates/kads-job/src/ledger.rs:42` | `LedgerKind::IntegrationRequest => "integration-request"` | ledger event kind; name collides with UnitStatus | persistence | A |
| `crates/kads-job/src/ledger.rs:198-200` | `gate(): unit BlockedBuild\|BlockedDiagnostic -> Gate::Blocked` | a blocked unit is not re-run | gate/occupancy | A |
| `crates/kads-job/src/ledger.rs:253-254` | `validate_plan: decision must be "retry"` | diagnostic decision check | engine-transition | E |
| `crates/kads-job/src/ledger.rs:334-336` | `hold() accepts only BlockedBuild\|BlockedDiagnostic\|Exhausted\|Held` | allowed hold states | engine-transition | A |
| `crates/kads-job/src/ledger.rs:341-358` | `hold(): writes holds row, blocked_stamp, set_status` | hold transition | engine-transition | A |
| `crates/kads-job/src/ledger.rs:377-384` | `release_if_stamp_changed: BlockedBuild\|BlockedDiagnostic -> Queued once` | blocked unit released when fix base changes | engine-transition | A |
| `crates/kads-job/src/escalate.rs:9` | `use UnitKind, UnitStatus` | import line | definition | E |
| `crates/kads-job/src/escalate.rs:32-36` | `ladder = tiers.ladder.feature if Feature else ladder.bug` | escalation ladder chosen by kind | engine-transition | C |
| `crates/kads-job/src/escalate.rs:80-92` | `rung "human" -> HumanQueue; "defer" -> Deferred; other -> Queued with tier, escalation_level+1` | escalation rung outcome | engine-transition | A |
| `crates/kads-job/src/escalate.rs:94-105` | `set_status; HumanQueue appends Notify event` | human queue notifies owner | engine-transition | A |
| `crates/kads-job/src/review_job.rs:34` | `import ReviewKind etc.` | import line | definition | E |
| `crates/kads-job/src/review_job.rs:91-93` | `review start only if status InQa\|FeatureVerify, else NotAvailable` | review may start only from review-awaiting states | engine-transition | A |
| `crates/kads-job/src/review_job.rs:98` | `set_status Reviewing, reviewer_lane recorded` | review claims unit | engine-transition | A |
| `crates/kads-job/src/review_job.rs:116-120` | `still Reviewing on error -> run::restore to prev` | review failure restores state | engine-transition | A |
| `crates/kads-job/src/review_job.rs:226,266` | `SessionRequest role: LaneRole::Review` | review session carries role Review | persistence | B |
| `crates/kads-job/src/review_job.rs:296,308,661` | `finish_session / ledger "driver-error"` | review driver failure (session outcome string) | engine-transition | E |
| `crates/kads-job/src/review_job.rs:412-416` | `max_rounds = feature_max_rounds if Feature else max_rounds_bug` | review rounds cap by kind | engine-transition | C |
| `crates/kads-job/src/review_job.rs:426-429` | `accept_fixed_enabled and two_stage_features passed into decide()` | review options by policy | engine-transition | C |
| `crates/kads-job/src/review_job.rs:470-472` | `Retry decision: set_status(prev.status)` | review retry keeps state | engine-transition | A |
| `crates/kads-job/src/review_job.rs:488-495` | `code-stage accept on feature with two-stage -> set_status FeatureVerify` | two-stage feature review | engine-transition | C |
| `crates/kads-job/src/review_job.rs:508-513` | `Accept -> status Accepted, lane cleared, commit_accept` | accept is terminal for the fix path | engine-transition | A |
| `crates/kads-job/src/review_job.rs:549` | `event reviewing -> accepted` | transition event text | engine-transition | A |
| `crates/kads-job/src/review_job.rs:554` | `append_line(exports_dir / export_file(unit), row.tsv())` | accepted row written to a TSV export named by kind/ci | engine-transition | C |
| `crates/kads-job/src/review_job.rs:574-586` | `Rework: round += 1, same lane, set_status Rework` | send back to fix lane, same session | engine-transition | A |
| `crates/kads-job/src/review_job.rs:588-605` | `Escalate decision: verdict event, then escalate::escalate (line 604)` | escalate on rejection or rounds exhausted | engine-transition | E |
| `crates/kads-job/src/review_job.rs:638-649` | `append_rejection(kind, record) -> REJECTIONS.jsonl` | rejection log per review kind | persistence | E |
| `crates/kads-job/src/review_job.rs:734-746` | `review_kind: Feature + data.qa_stage=="feature" -> FeatureVerify, Feature else FeatureCode, Claim, else Fix` | review stage chosen by kind and qa_stage | engine-transition | C |
| `crates/kads-job/src/review_job.rs:748-755` | `kind_name: fix / claim / feature-code / feature-verify` | review kind names in records | persistence | E |
| `crates/kads-job/src/review_job.rs:758-764` | `stage_name: "feature" for FeatureVerify else "code"` | stage written to review JSON | persistence | E |
| `crates/kads-job/src/review_job.rs:767-775` | `export_file: Feature -> FEATURES-ACCEPTED.tsv; ci -> CI-ACCEPTED.tsv; else ACCEPTED.tsv` | export file chosen by kind and ci flag | engine-transition | C |
| `crates/kads-job/src/review_job.rs:142,801` | `ReviewKind parameter on review entry and job` | review kind threaded through | persistence | C |
| `crates/kads-job/src/review.rs:73-80` | `ReviewKind {Fix, Claim, FeatureCode, FeatureVerify}` | review kind enum | definition | C |
| `crates/kads-job/src/review.rs:83-103` | `allowed(): Claim -> Confirm, [AcceptFixed], Dispute; others -> Accept, AcceptNote, [AcceptFixed], Rework, Reject` | verdict set by review kind | engine-transition | C |
| `crates/kads-job/src/review.rs:106-111` | `rework_form: Claim -> Dispute else Rework` | form of rejection by kind | engine-transition | C |
| `crates/kads-job/src/review.rs:158-170` | `ReviewInput: kind, round, max_rounds, two_stage_features` | decision inputs | engine-transition | C |
| `crates/kads-job/src/review.rs:297-313` | `fix dropped with founded evidence: round<max -> Rework else Escalate "rounds exhausted"` | reviewer fix drop handling | engine-transition | E |
| `crates/kads-job/src/review.rs:322-324` | `accept listing founded blocking entries -> rework_form, small_fix=false` | accept with blocking entries is rejected | engine-transition | C |
| `crates/kads-job/src/review.rs:327-368` | `rejection with founded evidence: REJECT -> Escalate "never reworked"; otherwise Rework while round<max` | rejection routing | engine-transition | E |
| `crates/kads-job/src/review.rs:329-353` | `rejection without evidence: first time Retry (re-ask), second time Accept(AcceptNote) unfounded` | unfounded rejection rule | engine-transition | E |
| `crates/kads-job/src/review.rs:370-386` | `rejection: round>=max -> Escalate "rounds exhausted"` | rounds cap | engine-transition | E |
| `crates/kads-job/src/review.rs:390-392` | `kind==FeatureCode && two_stage_features -> AdvanceToFeatureStage` | two-stage feature review gate | engine-transition | C |
| `crates/kads-job/src/brief.rs:84-87` | `verdict_words: Feature -> IMPLEMENTED, BLOCKED; else FIXED, ALREADY-FIXED, FALSE-POSITIVE, NEEDS-CONTEXT, BLOCKED` | verdict vocabulary in the review/fix prompt | explain/UI | C |
| `crates/kads-job/src/brief.rs:210` | `ReviewBrief.kind: ReviewKind` | brief input | explain/UI | C |
| `crates/kads-job/src/brief.rs:263-276` | `focus_text per ReviewKind (Fix / Claim / FeatureCode / FeatureVerify)` | reviewer focus text | explain/UI | C |
| `crates/kads-job/src/checks.rs:400-415` | `verdict_words(UnitKind): Feature -> IMPLEMENTED, BLOCKED; else fix vocabulary` | parses the agent verdict that drives the transition | engine-transition | C |
| `crates/kads-job/src/duet.rs:560` | `prompt var "queued" = packets still queued` | duet prompt text (packets, not units) | explain/UI | E |
| `crates/kads-job/src/duet.rs:723` | `child SessionRequest role: req.role` | duet child session inherits role | persistence | B |
| `crates/kads-job/src/duet.rs:937` | `Outcome::DriverError -> "driver-error"` | session outcome name | persistence | E |

### kads-cli

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-cli/src/lane.rs:8,22-23,37,74` | `lane role/kind in lane table` | lane listing | explain/UI | B |
| `crates/kads-cli/src/status.rs:7,30,71` | `lane role in status rows` | status output | explain/UI | B |
| `crates/kads-cli/src/supervisor.rs:24` | `use EventKind, LaneRole` | import line | definition | E |
| `crates/kads-cli/src/supervisor.rs:559` | `start event data.role` | start recorded with role | persistence | B |
| `crates/kads-cli/src/supervisor.rs:678-693` | `if start.role == Review -> run_review; else fix/diagnostic path` | supervisor routes a started session by role | engine-transition | B |
| `crates/kads-cli/src/supervisor.rs:695-700` | `needs_diagnostic data flag -> run_diagnostic` | supervisor routes by data flag, not status | engine-transition | E |
| `crates/kads-cli/src/policy.rs:132` | `LaneView role: lane.role` | policy scope match | gate/occupancy | B |
| `crates/kads-cli/src/policy.rs:165` | `info json role and kind` | policy explain output | explain/UI | B |
| `crates/kads-cli/src/doctor.rs:14` | `use BlockKind, LaneRole, OnStale, UnitStatus` | import line | definition | E |
| `crates/kads-cli/src/doctor.rs:175` | `check "[ladder].doctor" present` | config check | config | C |
| `crates/kads-cli/src/doctor.rs:396-405` | `units in Waiting with depends_on missing` | dependency doctor rule | explain/UI | A |
| `crates/kads-cli/src/doctor.rs:423-432` | `for each enabled Fix lane: units is_fix_dispatchable and lane.kind accepts` | lane-ready info rule | explain/UI | D |
| `crates/kads-cli/src/doctor.rs:485-504` | `slot group with lanes holding holds_slot_in_review` | doctor warns that review serialises a slot group | gate/occupancy | E |
| `crates/kads-cli/src/ops_cmds.rs:13` | `use UnitKind, UnitStatus` | import line | definition | E |
| `crates/kads-cli/src/ops_cmds.rs:683-689` | `unit add: kind parsed into UnitKind` | operator creates a unit of any kind | engine-transition | C |
| `crates/kads-cli/src/ops_cmds.rs:713` | `print added unit status` | operator output | explain/UI | A |
| `crates/kads-cli/src/ops_cmds.rs:735` | `unit list --status filter u.status == s` | operator listing | explain/UI | A |
| `crates/kads-cli/src/ops_cmds.rs:756` | `print u.status` | operator output | explain/UI | A |
| `crates/kads-cli/src/ops_cmds.rs:768-790` | `unit set-status: parses any UnitStatus, store.set_status with no transition check` | operator can force any state (bypasses engine) | engine-transition | A |
| `crates/kads-cli/src/ops_cmds.rs:839` | `backup event data "accepted" count` | backup report key | metrics | E |
| `crates/kads-cli/src/import.rs:13` | `use BlockKind, EventKind, PacketVerdict, UnitKind, UnitStatus, Verdict` | import line | definition | E |
| `crates/kads-cli/src/import.rs:44-54` | `DATA_FILES incl ACCEPTED.tsv, FEATURES-ACCEPTED.tsv, CI-ACCEPTED.tsv` | legacy export file names read on import | import/legacy | C |
| `crates/kads-cli/src/import.rs:57-62` | `FLAGS incl BUGS-HOLD, FEATURES-ON, PATROL-HOLD` | legacy flags stored as kv | import/legacy | E |
| `crates/kads-cli/src/import.rs:157` | `legacy dirs "state", "rework", "issues"` | legacy directory names | import/legacy | E |
| `crates/kads-cli/src/import.rs:361` | `report by unit.status.as_str()` | import report counts | import/legacy | A |
| `crates/kads-cli/src/import.rs:508-514` | `new_unit + set_status helper (writes status and reason)` | import writes status directly | import/legacy | A |
| `crates/kads-cli/src/import.rs:581-597` | `bug inventory row: kind Bug, status from map_bug_status(queue_status)` | legacy bug rows | import/legacy | C |
| `crates/kads-cli/src/import.rs:599-632` | `map_bug_status: ready/claimed/running->Queued; in-qa->InQa; rework; retry; precheck; no-result; driver-error; build-failed/blocked-build; blocked-diagnostic; budget-exhausted->Exhausted; escalated; deferred; accept*/confirm*->Accepted; parked*; else Waiting` | legacy queue_status to UnitStatus | import/legacy | A |
| `crates/kads-cli/src/import.rs:707-730` | `map_feature_status: ready/claimed->Queued; merged->Integrated; accepted-awaiting-train->Accepted; waiting-* -> Waiting; frontier-exhausted -> FrontierExhausted; budget-exhausted; blocked-build; blocked-diagnostic; invalid-escalation-tier -> Held` | legacy feature status to UnitStatus | import/legacy | A |
| `crates/kads-cli/src/import.rs:749-750` | `feature rows forced to UnitKind::Feature` | feature inventory kind | import/legacy | C |
| `crates/kads-cli/src/import.rs:792-816` | `legacy_kind: Feature if record kind, item kind, acceptance list or feature lane; Claim; Port id; else Bug` | kind inference for legacy state records | import/legacy | C |
| `crates/kads-cli/src/import.rs:824-847` | `feature_lanes: lanes whose tiers are all feature-ladder tiers (sonnet/opus + config)` | which lanes count as feature lanes | import/legacy | C |
| `crates/kads-cli/src/import.rs:850-873` | `map_outcome: accept*/confirm* -> Accepted; in-qa; rework; retry; precheck; running/batched/claimed/infra-paused -> Queued; no-result; driver-error; build-failed; escalated; deferred; parked*; else Held` | legacy outcome to UnitStatus | import/legacy | A |
| `crates/kads-cli/src/import.rs:882-900` | `state_records: kind via legacy_kind; status via map_outcome; lane and round copied` | legacy state record import | import/legacy | A |
| `crates/kads-cli/src/import.rs:925-934` | `legacy rework records set Rework unless Accepted or Integrated` | legacy rework records | import/legacy | A |
| `crates/kads-cli/src/import.rs:952` | `bump units_by_source "rework"` | import counter | import/legacy | A |
| `crates/kads-cli/src/import.rs:1016` | `pct only applied when kind == Bug` | bug percentage import | import/legacy | C |
| `crates/kads-cli/src/import.rs:1046` | `pct only applied when kind == Feature` | feature percentage import | import/legacy | C |
| `crates/kads-cli/src/import.rs:1059-1090` | `feature tier from ladder start(pct); skipped unless kind == Feature (1077)` | feature tier import | import/legacy | C |
| `crates/kads-cli/src/import.rs:1139-1158` | `issues status blocked* / budget-exhausted -> BlockedDiagnostic, BlockedBuild or Exhausted unless Accepted or Integrated` | hold states from issues records | import/legacy | A |
| `crates/kads-cli/src/import.rs:1178-1181` | `accepted TSVs: ACCEPTED -> Bug; FEATURES-ACCEPTED -> Feature; CI-ACCEPTED -> Bug with ci=true` | legacy accepted ledger kind and ci mapping | import/legacy | C |
| `crates/kads-cli/src/import.rs:1255-1264` | `accepted row for existing unit: skip if Integrated; set Accepted unless already Accepted` | accepted ledger promotes units | import/legacy | A |
| `crates/kads-cli/src/import.rs:1266-1273` | `accepted row for unknown unit: new unit with row.kind, ci, status Accepted` | accepted ledger creates units | import/legacy | C |

### kads-stages

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-stages/src/digest.rs:14` | `use LaneRole, UnitKind, UnitStatus` | import line | definition | E |
| `crates/kads-stages/src/digest.rs:23-24` | `ESCALATED = escalated, human-queue, deferred` | event summaries counted as escalations | metrics | A |
| `crates/kads-stages/src/digest.rs:26` | `QUEUED = Queued\|Rework\|Retry\|Precheck` | units a fix lane can start | metrics | A |
| `crates/kads-stages/src/digest.rs:66-72` | `queued count with QUEUED set; "no fix session in 2 h" attention when queued and no Fix session` | pipeline stall alert | metrics | A |
| `crates/kads-stages/src/digest.rs:91-92` | `accepted counted by Feature and Claim kind` | digest counts | metrics | C |
| `crates/kads-stages/src/digest.rs:109` | `verdict decision == "rework" counted` | rework count | metrics | E |
| `crates/kads-stages/src/digest.rs:128` | `event summary to_status in ESCALATED` | escalation list | metrics | A |
| `crates/kads-stages/src/digest.rs:186` | `to_status(summary) == "integrated"` | integrated units this week | metrics | A |
| `crates/kads-stages/src/digest.rs:192` | `fix sessions counted by role == Fix` | fix sessions per week | metrics | B |
| `crates/kads-stages/src/benchmark.rs:23` | `use EventKind, LaneRole, UnitKind` | import line | definition | E |
| `crates/kads-stages/src/benchmark.rs:207-209` | `skip unless role == Fix, purpose "implementation", state done\|killed` | which sessions count as attempts | metrics | B |
| `crates/kads-stages/src/benchmark.rs:214-218` | `kind Bug -> "bug", Feature -> "feature", else skipped` | benchmark buckets by kind | metrics | C |
| `crates/kads-stages/src/benchmark.rs:249-251` | `verdict decision "rework" / "accept" from event data` | first-pass rate inputs | metrics | E |

### kads-train

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-train/src/train.rs:21` | `use EventKind, UnitKind, UnitStatus` | import line | definition | E |
| `crates/kads-train/src/train.rs:441` | `promote: merged units -> set_unit_status Integrated` | merged units reach Integrated | train | A |
| `crates/kads-train/src/train.rs:443-454` | `promote: each Deferred unit -> escalation_level 0, set Queued "requeued at level 1"` | deferred units return to the queue on promote | train | A |
| `crates/kads-train/src/train.rs:507-509` | `branch merge skipped if unit is PortPending or IntegrationRequest` | port/integration pending blocks merge | train | A |
| `crates/kads-train/src/train.rs:715` | `queue_port failure -> set_unit_status PortPending` | port job pending | train | A |
| `crates/kads-train/src/train.rs:738` | `ensure_testfix: create TestFix unit "testfix-<name>"` | failing train test becomes a bug-lane unit | train | C |
| `crates/kads-train/src/port.rs:33-35` | `original.kind == Port -> refuse to port again` | port units are not re-ported | train | C |
| `crates/kads-train/src/port.rs:46-51` | `port.status.is_final() -> reopen to Queued` | port job reopened on new request | train | A |
| `crates/kads-train/src/port.rs:59` | `Unit::new kind UnitKind::Port` | port unit created by kind | train | C |
| `crates/kads-train/src/port.rs:81` | `set_status(original, PortPending)` | original waits for port | train | A |
| `crates/kads-train/src/autopilot.rs:95-130` | `BlockedBuild units revived to Queued while revive budget remains and base moved` | autopilot revive | train | A |
| `crates/kads-train/src/autopilot.rs:146-171` | `BlockedDiagnostic retried to Queued after window unless reason has blocked/split` | autopilot diagnostic retry | train | A |
| `crates/kads-train/src/autopilot.rs:203` | `queued = units_with_status(Queued) non-empty` | fix-loop stall alert input | metrics | A |

### kads-ui

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-ui/src/viewmodel.rs:165` | `is_done: Accepted\|Integrated` | done for progress | metrics | A |
| `crates/kads-ui/src/viewmodel.rs:168-173` | `is_bug_kind = Bug\|Claim\|TestFix; is_feature_kind = Feature` | progress trackers grouped by kind | metrics | C |
| `crates/kads-ui/src/viewmodel.rs:279,310` | `lane role and session role emitted in vm JSON` | vm field | explain/UI | B |
| `crates/kads-ui/src/viewmodel.rs:454-465` | `health chips: Fix lanes and Review lanes counted by role` | health panel | explain/UI | B |
| `crates/kads-ui/src/viewmodel.rs:498-500` | `queued = Queued; in_qa = awaiting_review; rework = Rework` | queue line counts | metrics | A |
| `crates/kads-ui/src/viewmodel.rs:519-531` | `progress: done = is_done; left = !is_done && !is_final` | progress percentages | metrics | A |
| `crates/kads-ui/src/viewmodel.rs:574-578` | `features queued = Feature && Queued; "QA pending" = awaiting_review` | numbers panel | metrics | C |
| `crates/kads-ui/src/viewmodel.rs:590` | `ladder: is_open units per tier` | open units per tier | metrics | D |
| `crates/kads-ui/src/viewmodel.rs:606` | `tiers_note: tiers with kind Feature` | label text | explain/UI | C |
| `crates/kads-ui/src/viewmodel.rs:699-702` | `held units from last 24 h listed as info` | attention list | explain/UI | A |
| `crates/kads-ui/src/viewmodel.rs:723` | `open = count(is_open)` | open work count | metrics | D |

### kads-store

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-store/src/lib.rs:216-223` | `units_with_status(statuses): SQL IN over status text` | status set query used by train, autopilot, digest | persistence | A |
| `crates/kads-store/src/lib.rs:243-260` | `set_status: writes old to new, reason, since` | generic transition writer; no state rules | engine-transition | A |
| `crates/kads-store/src/lib.rs:278-296` | `claim_unit(from, to): compare-and-set on status in from` | claim transition used by fix and diagnostic | engine-transition | A |
| `crates/kads-store/src/lib.rs:322` | `sessions insert role.as_str()` | session role column | persistence | B |
| `crates/kads-store/src/lib.rs:827-833` | `units upsert writes status.as_str()` | status column | persistence | A |

### kads-adapters

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `crates/kads-adapters/src/types.rs:9,53` | `SessionRequest.role: LaneRole` | adapter request carries role | persistence | B |

### gui

| location | expression | behaviour | category | class |
|---|---|---|---|---|
| `gui/src/data.rs:105,247` | `LaneCard.role text from vm lanes[].role` | lane role shown in GUI | explain/UI | B |
| `gui/src/views/work.rs:54` | `lane role chip in lane card` | lane role shown in GUI | explain/UI | B |

## 6. Test-fixture hits (counts only)

| file | grep lines |
|---|---|
| `crates/kads-adapters/tests/adapters.rs` | 2 |
| `crates/kads-adapters/tests/no_push.rs` | 2 |
| `crates/kads-adapters/tests/runner.rs` | 2 |
| `crates/kads-cli/tests/dispatch_cli.rs` | 6 |
| `crates/kads-cli/tests/import.rs` | 27 |
| `crates/kads-cli/tests/ops.rs` | 4 |
| `crates/kads-cli/tests/supervisor.rs` | 9 |
| `crates/kads-core/tests/config_doc.rs` | 2 |
| `crates/kads-core/tests/examples.rs` | 2 |
| `crates/kads-dispatch/tests/engine.rs` | 36 |
| `crates/kads-dispatch/tests/explain.rs` | 16 |
| `crates/kads-dispatch/tests/gates.rs` | 47 |
| `crates/kads-job/tests/checks.rs` | 11 |
| `crates/kads-job/tests/diagnose.rs` | 15 |
| `crates/kads-job/tests/duet.rs` | 2 |
| `crates/kads-job/tests/ledger.rs` | 9 |
| `crates/kads-job/tests/review_job.rs` | 25 |
| `crates/kads-job/tests/run_fix.rs` | 30 |
| `crates/kads-quota/tests/quota.rs` | 3 |
| `crates/kads-stages/tests/metrics.rs` | 31 |
| `crates/kads-stages/tests/stages.rs` | 1 |
| `crates/kads-store/tests/commit_accept.rs` | 10 |
| `crates/kads-store/tests/read_only.rs` | 3 |
| `crates/kads-store/tests/store.rs` | 19 |
| `crates/kads-train/tests/autopilot.rs` | 31 |
| `crates/kads-train/tests/doctor_ci.rs` | 11 |
| `crates/kads-train/tests/train.rs` | 13 |
| `crates/kads-ui/tests/vm.rs` | 11 |
| `crates/kads-core/src/config/mod.rs (in-source #[cfg(test)])` | 10 |
| `crates/kads-core/src/model.rs (in-source #[cfg(test)])` | 9 |
| `crates/kads-core/src/records.rs (in-source #[cfg(test)])` | 1 |
| `crates/kads-stages/src/digest.rs (in-source #[cfg(test)])` | 2 |
| `gui/src/data.rs (in-source #[cfg(test)])` | 2 |
| **total** | **404** |

## 7. Excluded matches and name collisions

- `.status` on std::process output (exit status, not a unit state): `kads-job/src/checks.rs:108,148`, `kads-job/src/duet.rs:873`, `kads-adapters/src/fake.rs:229,252`, `kads-cli/src/ops_cmds.rs:504,637`, `kads-cli/src/supervisor.rs:304`, `kads-train/src/train.rs:961`, `kads-train/src/ci.rs:63,66`.
- `gui/src/views/mod.rs:185` `.role("tab")` is an accessibility role, not LaneRole.
- `kads-cli/src/ops_cmds.rs:839` backup report key `"accepted"` is a count, not a state.
- `"driver-error"` is also a session outcome string (`run.rs:342`, `diagnose.rs:246,254,290`, `review_job.rs:296,308,661`, `duet.rs:937`). It is not only a UnitStatus.
- `"integration-request"` (`ledger.rs:42`) is a ledger event kind, not the UnitStatus IntegrationRequest.
- `"queued"` in `duet.rs:560` lists packets, not units.
- `ledger.rs:254` single-quoted `'retry'` is the diagnostic decision, not a state.
- Store helpers (`store/src/lib.rs`) take the status as a parameter. They have no state rules of their own, so the rules sit in the callers listed above.

## 8. Not covered

- `examples/zene` TOML and the classic lane fields in config files. These are data and are read by the config rows above.
- Lane and unit kinds in `spec/` documents and `CONFIG.md`.
- Behaviour is read from the code and tests. Nothing was run and no test was executed.

