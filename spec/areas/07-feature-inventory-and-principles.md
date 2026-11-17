# 07. Feature inventory, design principles, state machine, failure modes, hard-wiring

Scope: what the current system does (the KADS reference implementation), what the Rust rewrite must keep, and what it must not carry over.

## Sources and legend

| Tag | File (read-only) |
| --- | --- |
| BP | `/home/kruzzzzy/.local/share/zene-bunny-fix/docs/BLUEPRINT.md` (section number given) |
| RM | `/home/kruzzzzy/.local/share/zene-bunny-fix/README.md` (line number given) |
| WF | `/home/kruzzzzy/.local/share/zene-bunny-fix/qwen/WORKFLOW.md` (paragraph number given, counting from line 1) |
| PF | `/home/kruzzzzy/Documents/AI_KOS_PROJECT/projects/zene-studio-program/plans/PIPELINE-FIND-TO-MERGE.md` (section given) |

PF is a Zene-internal copy of BP with the same headings and the same stage content, plus Zene wording. Where the two differ, BP is cited. PF was read through section 17 and its heading list was checked against BP; its Appendix A and B match BP in structure.

Priority legend: **MUST** = the rewrite has the feature in v1. **SHOULD** = in v1 unless cut for time, with a recorded reason. **MAY** = optional or later. **DROP (reason)** = not carried over, reason given.

Numbers in the table are the current defaults. They are configuration in the rewrite (see section 5), not constants.

## 1. Feature inventory

### 1a. Cross-cutting, ops and state

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-001 | ops | Unit as the unit of work | Every bug, claim, feature, port, integration, test-fix or doctor job is one unit with a state file and a run folder. | BP 3, 13 | MUST |
| F-002 | ops | Unit kinds | Kinds: bug, claim (not-a-bug / already-fixed), feature, port (re-apply after conflict), integration request, test-fix, doctor. | BP 6.1, 9.3, 11; WF 8 | MUST |
| F-003 | ops | Stage separation | Finder, triage, fix loop, review loop, integrator and monitors run as separate long-running services that can each be restarted. | BP 3 (units table) | SHOULD (rewrite may use one binary with separate supervised tasks, but each stage must restart alone) |
| F-004 | ops | Graceful stop by stop file | `STOP-FIX`, `STOP-QA`, `STOP` make a loop finish running jobs, start none, and exit. | BP 3, 4, 17 | MUST |
| F-005 | ops | Hold files | Per-role holds: `PATROL-HOLD`, `QWEN-PAUSED`, `BUGS-HOLD` (features only), `LUNA-HOLD`, `PATROL-DISABLED`, `AUTOPILOT-OFF`. Holds are checked every loop. | BP 4, 17; WF 55 | MUST (generalise to one holds directory, one file per role or kind) |
| F-006 | ops | Live config, read each loop | Routing, caps, thresholds and lanes are small files re-read every loop; no restart to change policy. | BP 1 (principle 9), 6.3, 17 | MUST |
| F-007 | ops | Append-only JSONL ledgers | Decisions, rejections, escalations, train log, usage and triage decisions are appended, never rewritten. | BP 14; WF 17 | MUST |
| F-008 | ops | Per-attempt run folder | Each attempt has brief, session log, record, build logs, negative-control output, leftovers. | BP 3, 7, 14 | MUST |
| F-009 | ops | Per-job worktree and branch | Each job gets its own git worktree and branch; the build tree is per worktree. | BP 7.1; WF 9 | MUST |
| F-010 | ops | Push blocked in the sandbox | Git config rewrites every push URL to an invalid one inside the job. | BP 7.3, 17 | MUST |
| F-011 | ops | Write jail | Agent write access limited to worktree, git common dir, run folder, tmp and build caches (Landlock on Linux). | BP 7.3, 18 | MUST (Linux backend); other OSes SHOULD use an equivalent or refuse to run |
| F-012 | ops | Read-only search tools | Agents get a read-only search tool and an `rg` whose output is capped (120 lines). | BP 7.3 | SHOULD |
| F-013 | ops | Credentials out of config | Credentials are read by wrapper from the provider login file or env; never printed, never written to a model config; configs use `${ENV}` expansion. | BP 17 | MUST |
| F-014 | adapt | Harness adapter contract | Each harness is an adapter: start session, send brief, resume session id, read structured report, report usage, stop. Adapters: OpenCode, DeepSeek Harness, MiniMax Code, Claude Code, Codex CLI, local Ollama. | BP 2, 7.3; RM 9, 109-112 | MUST (trait). Concrete vendor adapters: DROP the list, keep one reference adapter per family |
| F-015 | adapt | Dedicated harness data dir | A harness runs with its own config dir and one MCP server, not the user's personal MCP servers and skills (148k input tokens per turn otherwise). | BP 18 | MUST |
| F-016 | ops | Per-session paid cost cap | The harness wrapper kills a session past a per-model dollar cap (`PAID_SESSION_CAP_USD`). | BP 12.3, 16; App. B | MUST |
| F-017 | ops | Session watchdogs | Stopped after 45 min session silence; harness wrapper: 240 s to first event, 1500 s quiet. No wall-clock kill. | BP 7.4, App. B | MUST |
| F-018 | ops | Long-run notice | At 6 h of a session the owner is notified; nothing is killed. | BP 7.4 | MUST |
| F-019 | ops | Usage capture per attempt | Per-step token counts, cost, exit code, stalled flag and error flag written per attempt. | BP 14 | MUST |
| F-020 | ops | Transient failure classing | Rate limit, quota, 5xx, timeout and connection errors are transient: model rests 900 s, job re-queued unchanged. | BP 6.3, 10.3, App. B | MUST |
| F-021 | ops | Quiet session counts as rate-limited | A session that goes silent rests its model longer than a normal transient failure. | BP 6.3 | SHOULD |
| F-022 | ops | Usage-limit pause is not a block | A usage-limit pause (Luna, free model, Claude) must not mark the issue blocked-build. | WF 34 | MUST |
| F-023 | ops | Infrastructure failure is not an attempt | Outages, limits and connection faults consume no round and no escalation step. | BP 1 (principle 5), 10.3, 18 | MUST |
| F-024 | ops | Usage-limit reviews are cancelled, not counted | A review cut short by a usage limit is recorded as cancelled and excluded from metrics. | WF 39 | MUST |
| F-025 | ops | Model schedule windows | Blocked time windows per model (e.g. peak-price hours). | BP 6.3 | MAY |
| F-026 | ops | Plan usage ceiling | Finder will not start above a weekly usage ceiling (50 %); usage monitor rests paid models near a plan limit. | BP 4, 12.3, App. B | SHOULD (generic: per-model budget with a ceiling) |
| F-027 | ops | Claude 5-hour brake at 40 % | Usage monitor rests Claude lanes at 40 % of a 5-hour window. | project memory only (not in the four sources) | DROP (vendor plan specific; replaced by F-026 generic budgets) |
| F-028 | ops | Weekly-usage stop for subagents | Subagents stop at a weekly usage threshold; guard was turned off later. | project memory only | DROP (plan specific, already switched off) |
| F-029 | ops | Free-model auto-retirement | A model that stops serving third-party callers is rested and taken out of rotation. | BP 18 | SHOULD |
| F-030 | ops | Notification adapter | One adapter with backends: command, generic/Slack/Discord webhook (field name configurable), ntfy, Telegram, file, none; several at once; config read on each message; `--check` command. | RM 49-51, 86-99; BP 16.2 | MUST |
| F-031 | ops | Notify only on pipeline-level events | Alerts only for promotions, failed trains, doctor failures, sessions past 6 h, exhausted ladders, scheduled lane changes, pipeline stalls. Routine progress goes to the digest. | BP 16.2; WF 53-54 | MUST |
| F-032 | metrics | Daily digest | Daily summary (default 09:00): counts, new held issues, failures. Monday adds a scorecard (issues integrated, work sessions per issue, trains, held). | WF 53-54 | SHOULD |
| F-033 | ops | Held-issue log | An issue that becomes blocked or budget-exhausted is logged in `issues/held.log`; digest lists it; no per-issue messages. | WF 36 | MUST |
| F-034 | ops | Pipeline stall alert | Alert when fix/QA loop is down on two hourly runs, or no train for 72 h (at most once a day). | WF 53-54 | MUST |
| F-035 | ops | Autopilot timer | Hourly autopilot repairs recoverable states (F-036 to F-038); off switch file `AUTOPILOT-OFF`. It never deletes a worktree or branch, never rewrites commits, never runs a model itself. | WF 44-47 | MUST |
| F-036 | ops | Auto-recover blocked-build | A blocked-build on an owned tree with no commits of its own is fast-forwarded to the newest train, at most 2 times per issue. Trees with their own commits are left alone. | WF 48-49 | MUST |
| F-037 | ops | Auto-retry blocked-diagnostic | A diagnostic that failed or gave no plan is re-run once after 6 h. A real "blocked" or "split" verdict is kept. | WF 50 | MUST |
| F-038 | ops | OOM-adaptive build parallelism | If the merge train is OOM-killed, its job count halves (8 to 4 to 2) for the full test bar. | WF 51 | MUST |
| F-039 | ops | Service supervision and timers | Units run under systemd user units or an equivalent supervisor; timers trigger the train, usage monitor, autopilot and digest. | BP 3 (units table); WF 44 | SHOULD (the rewrite supervises its own tasks; systemd is one deployment option) |
| F-040 | ops | Memory governor | Sessions start only while free RAM is above a floor (4 GB in BP; 6 GB, or 12 GB while a game-mode process runs in the reference); memory caps per service. | BP 6.4; RAM caps (project memory, not in the four sources) | MUST (floor configurable) |
| F-041 | ops | Build-slot jobserver and command shims | Parallel agents share a build-slot pool and shim commands so they cannot exhaust RAM or CPU. | RM 111 (`bunny/`); WF 20-24 | MUST |
| F-042 | ops | Disk check before builds | Free disk checked before a large build; targeted builds only; shared compiler cache; test binaries stripped of debug info. | BP 17 | SHOULD |
| F-043 | ops | Tolerant network settings | Harness network settings tolerate slow connections; IPv4-first DNS workaround for a Node-based harness. | BP 17, 18 | SHOULD |
| F-044 | ops | Crash-safe process kill | Kill only a process whose command line was printed and matched exactly; never `pgrep -f` based kills. | BP 18 | MUST |
| F-045 | ops | Structured logs | fix, QA, merge-train, autopilot and status logs; one line per decision. | BP 3; WF 17 | MUST |
| F-046 | ops | Atomic state and locks | Canonical per-issue locks prevent aliases or batch members running concurrently; one train at a time by file lock. | WF 10; BP 11 | MUST |
| F-047 | ops | Single-writer ownership | Only the integrator touches the integration worktree; nothing else runs in it during a train. | BP 11, 17 | MUST |
| F-048 | ops | Resume after restart | Every loop resumes from state files; triage journals every classifier call by input hash so runs resume. | BP 3, 5 | MUST |
| F-049 | ops | Human-gated outputs | Promoted trains go to a human approval point in a company setting; escalation exhaustion, driver errors and doctor failures go to a human queue. | BP 12.4 | SHOULD |
| F-050 | ops | Never give agents production access | Each job has its own sandbox with push blocked and scoped tokens only. | RM 101; BP 12.1 | MUST |

### 1b. Find (finder / patrol)

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-051 | find | Snapshot from git | The finder reads a git snapshot of the base tip, never a working tree, so half-edited files are never read. | BP 4.2 | MUST |
| F-052 | find | Slice packing | About 230 KB slices: owned files whole with line numbers (FILE); inherited files changed by the project as diffs against the upstream base (DIFF); optionally unchanged inherited files whole. | BP 4.2 | MUST (configurable "owned / inherited / vendored" split) |
| F-053 | find | Data-table skip | Files over 300 KB are treated as data tables and skipped. | BP 4.2, App. B | MUST |
| F-054 | find | Rotating slice boundaries | Boundaries move each pass so no bug always sits on a slice edge. | BP 4.3 | SHOULD |
| F-055 | find | Review angles | Angles rotate per pass: general, threads/realtime, undo, lifetime, edges, ui. Angle texts are per-repo prompt config. | BP 4.3, A.1 | SHOULD (mechanism MUST, the six Zene angles are config) |
| F-056 | find | Read-only finder | Finder gets its slice on stdin with no tools; parallel slice workers (3). | BP 4.4, App. B | MUST |
| F-057 | find | Strict finding parser | Parse `BUG n:` blocks with title, where, what, when, fix, difficulty, confidence; reject blocks missing required fields. | BP 4.5, 14 | MUST |
| F-058 | find | Finding ledger with stable key | Findings appended to `findings.jsonl` with stable key, pass, slice, angle, revision and text. | BP 14 | MUST |
| F-059 | find | Known-by-design list | Repo-specific list of intended behaviours passed to the finder to cut known false positives. | BP A.1 | MUST (as repo config) |
| F-060 | find | Low-confidence findings kept | Finder reports low-confidence suspicions marked `low`; triage removes noise later. | BP 4 (why), A.1 | MUST |
| F-061 | find | Finder restart on new base | Every new base restarts the patrol. | BP 4 (last line), 11.1 step 7 | MUST |
| F-062 | find | Pass status file | Progress per pass written to a status file. | BP 4.5 | SHOULD |
| F-063 | find | Finder model is a config role | The finder is any configured agent/model for the role "finder" (read-only). | BP 2 | MUST |

### 1c. Triage

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-064 | triage | Embedding dedup | Findings embedded (title, what, when, fix) and compared only within the same source file. | BP 5.1 | MUST (embedding provider pluggable) |
| F-065 | triage | Cosine bands | At or above HI 0.94 = same; below LO 0.84 = different; between: ask the classifier. | BP 5.1, App. B | MUST (calibrated per repo) |
| F-066 | triage | Average-linkage clustering | Join at distance T 0.40; two findings from the same pass are never joined. | BP 5.1 | MUST |
| F-067 | triage | Known clusters are fixed | A new finding joins an existing cluster or starts its own; clusters already in a fixer's hands count as known. | BP 5.1 | MUST |
| F-068 | triage | Representative from newest pass | Each cluster's text comes from the member of the latest pass, matching newest code. | BP 5.1 | SHOULD |
| F-069 | triage | Dedup calibration | Gold-set measurement of pairwise precision and recall for dedup thresholds. | BP 5.1, 12.2 | SHOULD |
| F-070 | triage | Realness questions | Classifier answers real (score 1-5), still_present, false_positive, already_fixed (probabilities) for each new cluster. | BP 5.2, A.3 | MUST |
| F-071 | triage | Disposition rules | likely_false_positive, already_fixed, likely_open_bug, needs_context, by the conservative thresholds in BP 5.2. | BP 5.2, App. B | MUST |
| F-072 | triage | Unsure never discards | "Unsure" maps to needs_context, never to not-a-bug; the fixer must reproduce. | BP 1 (principle 4), 15 | MUST |
| F-073 | triage | Per-bug difficulty v2 | Easy/hard/context probabilities per bug. Labelled 92 % of the queue needs_context, so not used for routing. | BP 5.3 | MAY (keep the code path; do not default to it) |
| F-074 | triage | Pairwise difficulty ranking | Merge sort over queued items asking "which is harder?" in both orders; binary insertion for new items; output a percentile per item (0 = easiest). | BP 5.3, A.5 | MUST |
| F-075 | triage | Feature ranking | Features ranked by the same pairwise method. | BP 5.3 | MUST |
| F-076 | triage | Re-triage of open items | Before fixer time is spent, realness is asked again against the current base; `already_fixed` or false-positive results drop the item. Undo = delete the ledger file. | BP 5.4 | MUST |
| F-077 | triage | Root-cause families | Connected components over code, text and pattern signals; identifier named by more than 25 items is not a link; families of 3-25 cut at 0.18; judge threshold 0.25. | BP 5.5, App. B | SHOULD (valuable, complex; v1 may ship with a manual grouping command if cut) |
| F-078 | triage | Pattern signal only strengthens | A keyword pattern never links two items alone. | BP 5.5 | SHOULD (part of F-077) |
| F-079 | triage | Triage outputs | Queue files by bucket (easy, needs_context, hard), COUNTS.json, append-only decisions.jsonl including dropped findings and reasons. | BP 5.5, 14 | MUST |
| F-080 | triage | Decision provenance | Each decision records model digest, embedding digest, hash of exact classifier input, question version; a model change invalidates dependent decisions. | BP 14 | MUST |
| F-081 | triage | Classifier call journal | Each call journalled by input hash; model error stops the run and is never an answer. | BP 5, 14 | MUST |
| F-082 | triage | Frozen classifier per run | Refuse to run if the classifier model digest changes mid-campaign. | BP 12.2 | MUST |
| F-083 | triage | Calibrated structured answers | Classifier answers are probabilities, scores or a choice; prose is rejected. | BP 12.2 | MUST |
| F-084 | intake | Ingest from an issue tracker | Known bugs enter the queue from a CSV or the repo's issue tracker (issue #1 goal). | BP 19.1; RM 17-18 | MUST |
| F-085 | intake | Operator-entered items | The operator can add a bug, claim or feature directly, skipping the finder. | BP 19.1 (CSV start) | SHOULD |

### 1d. Queue and routing

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-086 | queue | Bug order | Likely-open first; then severity regex (realtime, data loss, crash); then difficulty percentile, easiest first. | BP 6.1 | MUST (severity regexes are config) |
| F-087 | queue | Work priority | Feature reworks, new feature units, bug reworks and port jobs, then untouched bugs. An in-flight unit is never served twice. | BP 6.1 | MUST |
| F-088 | queue | Same-file batching | Up to 3 untouched bugs in one file share one tree, build, session and review; unclaimed companions go back to the queue. | BP 6.2 | MUST |
| F-089 | queue | Root-cause job size | One systemic job covers at most 6 bugs. | BP 5.5, App. B | SHOULD (tied to F-077) |
| F-090 | queue | Routing policy by kind and difficulty | One routing policy file: allowed models per kind, sessions per model, preferred models for bugs, feature tier cuts, lane caps, easy-only lanes, local-model share, harness per model. | BP 6.3 | MUST |
| F-091 | queue | Starting tier for features | Feature starts in the tier set by percentile: below 0.65 middle tier, below 0.9 Sonnet-class, else Opus-class. | BP 6.3, App. B | MUST (cut points are config) |
| F-092 | queue | Per-kind reserved slots | `kind_sessions` reserves slots per kind so feature work cannot starve bug work. | BP 18 | MUST |
| F-093 | queue | Session slots as file locks | One lock per slot per model; a job takes a free slot or moves on; no blocking. | BP 6.3 | MUST (in Rust: advisory lock or semaphore with stale-lock recovery) |
| F-094 | queue | Named lanes | A lane is a named unit of capacity: model, effort, tiers served, enabled flag, max concurrent open lanes. | BP 6.3 | MUST |
| F-095 | queue | Lane holds its unit | A lane keeps a unit through review and rework; rework resumes the same session. | BP 6.3 | MUST |
| F-096 | queue | Easy-only lane | A lane may take only bugs at or below a difficulty percentile (e.g. 0.5). | BP 6.3, 12.3 | MUST |
| F-097 | queue | Model resting | A transiently failed model rests 900 s; the job is re-queued unchanged. | BP 6.3, App. B | MUST |
| F-098 | queue | Benchmark-informed routing | Routing order follows measured acceptance by difficulty; cheapest lane that is good enough is tried first. | RM 38-39; BP 1 (principle 10) | MUST |
| F-099 | queue | Autoscale fixers on review backlog | With 12 reviews pending, new fixer sessions halve; at 24 none start. | BP 6.4, App. B | MUST (thresholds config) |
| F-100 | queue | Reviewers scale with queue | One reviewer per waiting review, minimum 1, capped by the review cap. | BP 6.4 | MUST |
| F-101 | queue | Per-role caps file | Caps per role (fix, qa) for the reviewer model. | BP 6.3 (LUNA-CAP) | MUST (generalise to per-role caps) |
| F-102 | queue | Harness per model | A model is run through a chosen harness (config), e.g. one vendor in its own harness, another in a second harness. | BP 6.3 | MUST (as F-014 config) |
| F-103 | queue | Reviewer pacing | Reviewer sessions paced to a weekly reset so a plan is not exhausted. | project memory only; BP 17 scheduled policy | MAY |
| F-104 | queue | Scheduled lane changes | One-shot timers change lane state at a set time (e.g. after a usage reset). | BP 17 | MAY |
| F-105 | queue | Feature-free fallback | When features are held, bug lanes keep running; features-only mode for bug holds. | BP 17; WF 55 | MUST |

### 1e. Fix session

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-106 | fix | Job workspace | Dedicated worktree and branch per job, with build tree configured and built for the target. | BP 7.1 | MUST |
| F-107 | fix | Branch naming | Branch name pattern per kind (bugs/<id>, feat/<id>), with an issue id that stays stable across model changes. | BP 7.1; WF 1 | MUST |
| F-108 | fix | Brief composition | Brief has finding (or acceptance criteria) as JSON, where-to-start, definition of done, procedure, condensed rules, lessons from rejections, and on rework the earlier reviews. | BP 7.2, A.6 | MUST |
| F-109 | fix | Definition of done (six items) | Evidenced decision; deterministic regression that fails without the fix; fix at the cause with callers checked; no collateral damage; realtime/undo/command rules kept; registration and gates pass. | BP 7.2, A.6 | MUST |
| F-110 | fix | Procedure with RED then GREEN | Read, decide, write test and see RED, smallest fix and see GREEN, prove by reversing product hunks, run gates, write report, clean tree, run completion check. | BP 7.2, A.6 | MUST |
| F-111 | fix | Verdict vocabulary | Report first line: FIXED, ALREADY-FIXED, FALSE-POSITIVE, NEEDS-CONTEXT, BLOCKED. | BP A.6 step 6 | MUST |
| F-112 | fix | Honesty rule | Never guess a fix or fake a result; report NEEDS-CONTEXT or BLOCKED instead; reports, test evidence and judgement answers are never fabricated. | BP A.6 step 7; WF 12 | MUST |
| F-113 | fix | Lessons from rejections | Recent rejection categories feed back into the next brief. | BP 7.2, 16.2 | SHOULD |
| F-114 | fix | Session resume by session id | Rework continues the same harness session where the harness supports it; Claude lanes keep one session; persistent Luna sessions resume. | BP 10.1; WF 11 | MUST |
| F-115 | fix | No-commit retry | A session that ends with no commits gets one retry with a note, then escalates. | BP 7.5, 10.1 | MUST |
| F-116 | fix | Leftover handling | Uncommitted edits saved as a patch in the run folder, then reverted. | BP 7.5 | MUST |
| F-117 | fix | Attempt record | Record: head before and after, commits, files, verdict, minutes, exit code, leftovers, negative-control result, model, harness. | BP 14 | MUST |
| F-118 | fix | Claim handling | A claim (not-a-bug or already-fixed) is a unit kind; the fixer cites code; QA answers CONFIRM or DISPUTE. | BP 9.3, A.7 | MUST |
| F-119 | fix | Feature unit | A feature unit carries acceptance criteria and its own branch; its verdicts and tiers are separate from bugs. | BP 7.2, 10.2 | MUST |
| F-120 | fix | Tree preparation retry | A failed tree preparation is retried once at the same level, then the unit is blocked-build with its checkout stamp. | BP 10.1; WF 7 | MUST |
| F-121 | fix | Preparation failure stamp | An unchanged preparation failure is blocked on checkout, config and dependency stamp; a newer train alone does not retry it. | WF 7 | MUST |
| F-122 | fix | Build log folder | Every build and test log written as a new numbered file in the unit's log folder. | BP A.6 | SHOULD |
| F-123 | fix | Fix proof must be shown | Fixer records commands and exit codes for RED and GREEN; unpiped exit codes. | BP A.6 step 4b | MUST |
| F-124 | fix | Session budget per issue | At most 8 new work sessions per issue across implementations, repairs, integrations and diagnostics. | WF 6 | MUST |
| F-125 | fix | Repair does not reset correction | Mechanical repairs spend session budget but are not the "correction". One implementation and one correction, then a diagnostic checkpoint. | WF 5 | MUST |
| F-126 | fix | Diagnostic checkpoint | Read-only diagnostic must supply a changed cause or approach and concrete test scenarios; repeating the same plan cannot reset the counter. At most 2 diagnostic sessions per issue. | WF 5-6 | MUST |
| F-127 | fix | Focused integration sessions | At most 2 focused integration sessions per issue. | WF 6 | MUST |
| F-128 | fix | Stable issue id | One issue id across model changes, repeated ports and numbered manual port aliases; aliases resolve to the canonical id. | WF 1 | MUST |
| F-129 | fix | Batch members with own ledger | Each batch member has its own issue ledger, a shared session identity and apportioned session time. | WF 10 | SHOULD |
| F-130 | metrics | Session time per issue | Minutes per issue recorded; token coverage reported as partial. | WF 18 | SHOULD |
| F-131 | fix | Claim closure without fake regression | A claim of already-fixed or false-positive with no product change needs no new regression merely to submit it; QA still verifies the cited code. | WF 13 | MUST |
| F-132 | fix | Standing sandbox rules | Work only inside the worktree; no edits outside; no pushes. | BP 7.3; RM 101 | MUST |
| F-133 | fix | Write path into the unit's own tree | Agents may write only where F-011 allows; their git data is reachable (linked worktrees). | BP 18 | MUST |

### 1f. Mechanical checks (check stage)

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-134 | check | Submit check | Before review: branch has commits; tree clean; report exists; tests added or changed; gates pass on touched files; features also need agent command and snapshot regenerated, registrations, GUI path, docs, realtime and undo. | BP 8.1 | MUST |
| F-135 | check | Self-check section | The report must answer, with evidence: does the regression fail without the change; deterministic; fix at cause; collateral; if not-real, what shows it. | BP 8.1 | MUST |
| F-136 | check | Failure goes back to same session once | Pre-check or negative-control failure resumes the same session with the failure list, once per submission; not a review round. | BP 8, 7.5 | MUST |
| F-137 | check | Negative control | Revert product changes (keep tests, docs, manifests), build affected tests, run, restore, run again; result ok true / false / none. | BP 8.2 | MUST |
| F-138 | check | Build failure counts as RED | A build failure with product reverted counts as the test failing. | BP 8.2 | MUST |
| F-139 | check | Not-judged passes on | Negative control "not judged" (no product change, no test identified, build trouble, test also fails with fix) is recorded and sent to review. | BP 8.2 | MUST |
| F-140 | check | Proof reuse | Reuse a negative-control result only when base tree, source and test and build content, compiler inputs, prover version and hashed logs all match; doc-only changes may reuse; invalid proof is rerun. | WF 14 | SHOULD |
| F-141 | check | Scope guard | The patch must stay within the finding or unit; files outside the accepted patch are recorded and named to QA. | RM 79 (`scope_guard.py`); WF 38 | MUST |
| F-142 | check | Gates script with new-items rule | Gates fail only on items new in files the change touches; ratchet items that are red on the train are not the fixer's fault. | BP A.6 step 5, A.7, 18 | MUST (gate definition is repo config) |
| F-143 | check | Gates on previous train | Every gate that passed on the previous train must still pass after integration. | BP 11.1 step 6 | MUST |
| F-144 | check | Manifest and registry rules | New files must be registered in repo manifests in the same commit; tracked-file recipes regenerate factual registries. | BP A.6, A.7; WF 12 | SHOULD (manifest rule is repo config; mechanical regeneration MUST) |
| F-145 | check | Derived artefact regeneration | Commands snapshot, doc figures, all-sources and similar generated files regenerated from a live or built instance; the driver commits only mechanical changes. | BP 11.1 step 4; WF 12 | SHOULD |
| F-146 | check | Stuck detector | Session flagged as stuck from log activity. | RM 79 (`stuck_detector.py`) | SHOULD |
| F-147 | check | Conflict forecast | Forecast merge conflicts before a train. | RM 80 (`conflict_forecast.py`) | MAY |
| F-148 | check | Reviewer-diversity module | Checks reviewer independence (a different model or tier from the fixer). | RM 79 (`review_diversity.py`) | SHOULD (the rule is MUST, the module is an implementation detail) |

### 1g. Review

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-149 | review | Independent reviewer | Reviewer is a fresh session told it did not write the code; "verify, do not trust". | BP 1, 9.1, A.7 | MUST |
| F-150 | review | Reviewer re-proves RED | Reviewer reverses non-test hunks, rebuilds, runs, restores, and reports the exit codes. | BP 9.1 | MUST |
| F-151 | review | Review range = whole branch | The review covers the whole branch from its base, not only the latest round. | BP 9.1 | MUST |
| F-152 | review | Review limits | Report-only problems never block; reviewer never requires a platform the machine lacks; portability judged by reading code; a compile error with an API point still blocks. | BP 9.1, A.7 | MUST |
| F-153 | review | Reviewer does not run the full bar | Reviewer runs focused tests and the gates, not the full suite or the full gate script. | BP A.7 | SHOULD |
| F-154 | review | Reviewer does not commit or push | Reviewer commits nothing (unless the small-fix rule applies) and never pushes. | BP A.7, A.9 | MUST |
| F-155 | review | Verdict set | ACCEPT, ACCEPT-NOTE, ACCEPT-FIXED, REWORK, REJECT (fixes and features); CONFIRM, DISPUTE (claims). | BP 9.3 | MUST |
| F-156 | review | Evidence rule, ten categories | Rejections only for not-fixed, regression, crash-or-data-loss, realtime, ci-compile, test-proves-nothing, weakened-check, new-gate-item, missing-path, out-of-scope. | BP 9.2, A.8 | MUST |
| F-157 | review | Evidence regex | A blocking entry is valid only if its evidence matches a file:line or an exit-code pattern. | BP 9.2, App. B | MUST |
| F-158 | review | Invalid entries become notes | Invalid blocking entries are dropped and passed on as notes; the rework carries only valid entries. | BP 9.2 | MUST |
| F-159 | review | Re-ask once, then accept with notes | A rejection with no valid entry is sent back to the reviewer once with its own earlier answer quoted; still none, the work is accepted with notes. | BP 9.2, A.8 | MUST |
| F-160 | review | Rejection ledger | Every evidenced rejection appended to REJECTIONS.jsonl, with an "unfounded" flag. | BP 9.2, 14 | MUST |
| F-161 | review | Fenced JSON verdict | Reviewer answer ends with one fenced JSON block (verdict, summary, blocking, notes, rework_instructions); parse strictly. | BP 14 | MUST |
| F-162 | review | Reviewer small fixes | ACCEPT-FIXED: reviewer fixes a small blocking problem itself. Limits: 40 product lines in 3 files, 120 test lines in 4 files, 2 commits. | BP 9.4, QA-FIX.json, App. B | MUST |
| F-163 | review | Small-fix exclusions | Never for: missing GUI or agent path, test redesigned around a new seam, race or threading change, realtime beyond a one-line guard, or anything unsure. | BP 9.4, A.9 | MUST |
| F-164 | review | Never weaken in small fixes | A small fix may not weaken, skip, disable or delete a test, assertion, gate, ratchet or baseline. | BP 9.4, A.9 | MUST |
| F-165 | review | Re-prove reviewer fixes | verify step: size limits; no protected gate or baseline touched; no assertion removed; no skip added; rebuild and rerun focused tests; bug red-proof again from branch base. Failure drops the fix and re-asks. | BP 9.4 | MUST |
| F-166 | review | Two independent feature reviews | Code verifier first (correctness, realtime, undo, gates, registrations, licensing); then feature verifier (every criterion met and tested, GUI and agent path through one command, one undo step, old projects load, docs updated, no scope creep). | BP 9.5, A.10 | MUST |
| F-167 | review | Second reviewer for high-risk areas | Security, billing, migrations or tenant-isolation changes get a second reviewer with a different focus; both must accept. | BP 12.3 | SHOULD |
| F-168 | review | Reviewer tier differs from fixer | Reviewer model or tier differs from the fixer's, to avoid correlated blind spots. | BP 2, 12.3 | MUST (as a routing constraint) |
| F-169 | review | Review evidence supplement | Map the reachable workflow to observable proof; turn recurring mistakes into narrow checks. Review guidance, not a runtime checker. | BP 9 header (REVIEW-EVIDENCE.md) | SHOULD |
| F-170 | review | Repo rules pointer | Reviewer reads a named checklist section of the repo's agent rules file. | BP A.7 | SHOULD (config pointer) |

### 1h. Rework and escalation

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-171 | rework | Bounded rework rounds | REWORK returns the job to the same session with valid blocking entries as notes; at most 4 rounds. | BP 10.1, App. B | MUST |
| F-172 | rework | Bug escalation ladder | Level 1 strong cheap pool model (fresh session, all earlier reviews as notes); level 2 Sonnet-class lane; level 3 Opus-class lane; level 4 deferred until the next base, then restart at level 1. | BP 10.1 | MUST (ladder is config) |
| F-173 | rework | Escalation history | BUG-ESCALATIONS records level, base, and history of reason, round, to_level. | BP 10.1, 14 | MUST |
| F-174 | rework | Feature tier ladder | Free tier, then middle tier, then Sonnet-class, then Opus-class, then a human (donation goal in the reference). Moves recorded. | BP 10.2 | MUST |
| F-175 | rework | Parked feature keeps commits | A failed feature stays parked with commits on its branch; next tier receives the last review as notes. | BP 10.2 | MUST |
| F-176 | rework | Driver error parks | Driver errors park the unit with the error for a human. | BP 10.3 | MUST |
| F-177 | rework | Infrastructure never escalates | Outages, limits and connection failures never climb the ladder; the job is re-queued unchanged. | BP 10.3 | MUST |
| F-178 | rework | Give back lost rounds | Rounds and escalations lost to an outage are returned to the unit (was manual). | BP 18 | MUST |
| F-179 | rework | Human queue at ladder exhaustion | When every rung fails, a human is told and the unit waits in a human queue. | BP 10.2, 12.4 | MUST |
| F-180 | rework | Port job on conflict | An accepted bug patch that conflicts with the train becomes a port job: a fixer re-applies the fix by hand on the newest line; cherry-pick and merge are not used. | BP 11.1 step 2 | MUST |
| F-181 | rework | Integration request on conflict | An accepted patch that conflicts becomes one integration request, not another port issue. New conflicts wait for promotion and are pinned to the validated train. | WF 8 | MUST |
| F-182 | rework | Three-way apply in owned worktree | Integration requests apply the accepted patch with a three-way merge in a separate owned integration worktree; reverted patches use their original patch base. | WF 8 | MUST |
| F-183 | rework | Integration job queue | Integration jobs have their own queue file; a failed build requeues in that file, with no duplicate rework copy. | WF 35 | MUST |
| F-184 | rework | Integration cohort wait | Later trains wait while a runnable integration cohort is pending, correcting or in review; each member waits at most 24 h; members that stop holding the train stay queued and the owner is told once. | WF 8 | MUST |
| F-185 | rework | Integration needs an enabled capable lane | A feature integration runs only while an enabled, capable Claude lane and the feature switch exist. | WF 8 | SHOULD (generalise to "integration needs an enabled lane of at least tier X") |
| F-186 | rework | Accepted batches retained | Accepted batches and their companion patches are kept, not deleted. | WF 8 | SHOULD |
| F-187 | rework | No destruction of branches or worktrees | No accepted branch or user worktree is deleted or rewritten by the pipeline. | WF 30; autopilot rule WF 46 | MUST |
| F-188 | rework | Issues held in log | Issues that hit a budget or block are logged in held.log, not retried silently. | WF 36 | MUST |

### 1i. Integrate (merge train)

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-189 | integrate | Train cadence | Train runs on a timer (3 h in the reference); due when enough accepted branches wait or any has waited 24 h; one train at a time by file lock. | BP 11, App. B | MUST |
| F-190 | integrate | Candidate set | Accepted fix and feature commits not on the base, minus the manual exclude list and minus originals superseded by a port job. | BP 11.1 step 1 | MUST |
| F-191 | integrate | Dry-run merge classification | Each candidate is clean, a generated-docs-only conflict (keep the train side and regenerate), a bug conflict (port job), or a feature conflict (manual port). | BP 11.1 step 2 | MUST |
| F-192 | integrate | Union merge driver | Append-only lists merged with a union driver. | BP 11.1 step 2 | SHOULD |
| F-193 | integrate | Build everything on the new train | Train branch built after all merges; a build error pins to the last merge touching the failing file; revert and port, up to 6 reverts; if a revert is impossible, rebuild from base without that merge. | BP 11.1 step 3, App. B | MUST |
| F-194 | integrate | Full test bar vs baseline | Full test suite compared with a known-failures baseline file. | BP 11.1 step 5 | MUST |
| F-195 | integrate | Rerun new failures alone | A new failure is rerun alone; one that passes alone is load-flaky. | BP 11.1 step 5 | MUST |
| F-196 | integrate | Pin persistent failures | A persistent failure is pinned to the merge that touched its test source; if none, examined: flaky, crash stack, or first-parent bisect. | BP 11.1 step 5, 11.3 | MUST |
| F-197 | integrate | Confirm by reversal | A pinned merge is reverted and ported only once its revert is shown to fix the test. | BP 11.1 step 5 | MUST |
| F-198 | integrate | Flaky or unpinnable becomes test-fix job | Flaky or unpinnable failures become a test-fix job and join the baseline. | BP 11.1 step 5 | MUST |
| F-199 | integrate | Unpinnable crash blocks promotion | A crash that cannot be pinned blocks promotion. | BP 11.1 step 5 | MUST |
| F-200 | integrate | Mass-crash = one crash | Many failures sharing one crash exit code are one crash: read the stack first, do not revert by test source. | BP 11.3, 18 (proposed) | SHOULD (proposed in source, not yet built) |
| F-201 | integrate | Promotion | Move the fix base, write a status note, restart the finder on the new base, notify. Unresolved items mean no promotion, with reason logged. | BP 11.1 step 7 | MUST |
| F-202 | integrate | Pending request stays pending | A request that cannot be pinned on promotion stays pending and is reported, instead of aborting promotion. | WF 40 | MUST |
| F-203 | integrate | Manifest re-derivation | Test source manifests are re-derived from the manifest header's own regeneration block; a file missing from the hard-coded copy must not break the manifest check. | WF 40 | SHOULD |
| F-204 | integrate | Blank-line tolerant queue reader | Blank lines in JSONL queue files are skipped. | WF 40 | MUST |
| F-205 | integrate | Train doctor trigger | Starts after two runs failing with the same signature that the integrator could not pin. Signature = error lines with paths, numbers and hashes stripped. | BP 11.2 | MUST |
| F-206 | integrate | Doctor is diagnosis only | Doctor gets a self-contained brief (error excerpt, merges, diffs of touched files, earlier attempts) and a read-only checkout; must name at most 3 branches with file:line evidence, JSON. Doctor may not edit or build. | BP 11.2, A.11 | MUST |
| F-207 | integrate | Doctor answer verified | Every named branch must be one the failing train actually merged. | BP 11.2 | MUST |
| F-208 | integrate | Doctor applied through port jobs | Named branches are taken off and queued as port jobs; train restarts; the full bar decides whether the doctor was right. | BP 11.2 | MUST |
| F-209 | integrate | Doctor ladder | Repeat failure moves down a configurable list of lanes, strongest first; a rung whose model is unavailable is skipped; when all fail, a human is told. | BP 11.2 | MUST (list is config) |
| F-210 | integrate | Doctor sustained-fail config | Streak 2 to start; at most 3 exclusions per diagnosis. | BP App. B | MUST |
| F-211 | integrate | Max revert count | 6 reverts per train run. | BP App. B | MUST |
| F-212 | integrate | Regenerate and commit artefacts | After merges, derived artefacts regenerated and committed by the integrator. | BP 11.1 step 4 | SHOULD |
| F-213 | integrate | External CI gate | Optional external CI run on a branch pattern (reference: hosted CI on Qt 5 / MSVC, triggered by pushes to `ci/*`). | BP 15, 12.1 | MAY (an adapter hook; DROP the reference trigger) |
| F-214 | integrate | Cross-branch link errors | Read the linker message to find which branch changed what before pinning. | BP 11.3 | SHOULD (doctor brief carries the linker excerpt) |

### 1j. Metrics and observability

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-215 | metrics | Per-model benchmark | Per model and per harness, bugs and features separately: reviewed attempts, accepted %, first-pass %, mean difficulty, minutes per attempt, accepted per hour, output tokens per attempt and per accept, cost per accept at list and effective price. | BP 16.1 | MUST |
| F-216 | metrics | Difficulty-adjusted acceptance | Fit one logistic curve of acceptance against difficulty across models; report each model's difference from its own expected rate. | BP 16.1 | MUST |
| F-217 | metrics | Sample size shown | Every benchmark figure shows its sample size. | BP 16.1 | MUST |
| F-218 | metrics | Benchmark report file | Benchmark written to a markdown report. | BP 16.1 | SHOULD |
| F-219 | metrics | Rejection breakdown | Counts per blocking category per model, from REJECTIONS.jsonl. | BP 16.2 | MUST |
| F-220 | metrics | Status view | Live sessions per model and role, queues, usage per plan, all units with status, rounds, models, rejections, escalations and timeline; "repeated or troubled" filter (more than 2 rounds, more than 1 rejection, port jobs or escalations). | BP 16.2; RM 116-120 | MUST (CLI text and machine-readable output) |
| F-221 | metrics | Status text mode | Single text report command for the live status. | project CLAUDE.md (`zene_status.py --text`); WF 18 | SHOULD |
| F-222 | metrics | Workflow status and dashboard | WORKFLOW-STATUS.json/md separate integrated source fixes, test improvements, features and claim closures; baseline record since rollout. | WF 18 | SHOULD |
| F-223 | metrics | Token coverage reported as partial | Token and cost totals reported with coverage fraction, never presented as complete. | WF 18 | MUST |
| F-224 | metrics | Ancestry-based integration history | Integration history established from git ancestry and semantic-exclusion checks, and labelled as history, not fresh verification. | WF 18 | SHOULD |
| F-225 | metrics | Daily review agent | A scheduled reviewer reads the day's failures and proposes prompt or check fixes; report written. | project memory only | MAY (meta-tool; not in the four sources) |
| F-226 | metrics | Output tokens per accept | Cost and tokens per accepted unit. | BP 16.1 | MUST |

### 1k. Test and self-verification of the pipeline

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-227 | ops | Hermetic pipeline tests | Pipeline tests use fake model calls and temporary repositories, including real three-way conflicts, reverted accepted patches, lock behaviour, failed build gating, proof reuse, routing and manifest generation. | WF 20-26, 57 | MUST |
| F-228 | ops | Live-state tests | Tests that read live machine state (OpenCode free list, parallel workers). | RM 130-131 | DROP (environment-coupled; rewrite as hermetic tests) |
| F-229 | ops | Test runner | A single command runs all pipeline test modules and reports pass/fail counts. | RM 130; WF 20-24 | MUST |
| F-230 | ops | Migration of existing state | One-off migration of an existing workflow queue, with backups of originals. | WF 9, 16 (migrate_workflow.py) | MAY (import of the existing ledgers is SHOULD; the migration script itself is DROP) |
| F-231 | ops | Deployment hold and rollout baseline | Rollout hold and a recorded baseline for the first workflow version. | WF 26-30 | DROP (one-time rollout of the current system) |

### 1l. Adapt (rewrite goals)

| ID | Stage | Feature | One-line behaviour | Source | Priority |
| --- | --- | --- | --- | --- | --- |
| F-232 | adapt | Per-role agent selection | Pick any harness and model per role (finder, classifier, fixer, reviewer, integrator, doctor). | RM 3-6, 16-18; BP 2 | MUST |
| F-233 | adapt | Point at a repo | Configure one repository: paths, base branch, build and test commands, gates, manifests, rule files. | RM 16-18 | MUST |
| F-234 | adapt | Repo onboarding | Discover build and test commands from the repo or ask once and store them. | RM 16-18 (issue #1) | MAY (discovery); MUST (stored config) |
| F-235 | adapt | Pluggable classifier | Classifier interface with four operations (same_defect, realness, harder, same_cause); implementations: local model, hosted model, Claude with forced JSON. | BP 12.2 | MUST |
| F-236 | adapt | Pluggable embedding | Embedding provider behind an interface (reference: local nomic-embed-text). | BP 5.1, 12.2 | SHOULD |
| F-237 | adapt | Prompt files | Prompt templates are files, versioned, with `{placeholders}` filled at run time; never compiled into the binary. | BP App. A | MUST |
| F-238 | adapt | Repo rules condensed into brief | Rules from the repo's agent rules files are condensed into each brief; source files opened only for lookups. | BP A.6 | MUST |
| F-239 | adapt | Fix base branch name | The integration base is a named branch, not the main branch until promoted. | BP 12.1 | MUST |
| F-240 | adapt | Feature switch | A switch enables or disables feature work independently of bug work. | WF 8 (FEATURES-ON); WF 55 | MUST |
| F-241 | adapt | Notifications config file | Notify backends defined in one file, read on each message. | RM 86-99 | MUST |
| F-242 | adapt | Bot-to-human policy | Pipeline may never push to a remote or merge to main without a human, unless configured. | RM 101; BP 12.4 | MUST |
| F-243 | adapt | Agent-authoring attribution in commits | Commit messages end with the attribution line required by the operator's rules. | project context only | DROP (the rewrite's own commit policy is out of scope here; decide in section 06) |

## 2. Design principles as testable requirements

Each principle from BP section 1 is restated as a requirement. The test is what a v1 acceptance suite must check, using fake agents and temp repos where possible.

| ID | Requirement | Test |
| --- | --- | --- |
| P-01 | Roles are separate sessions. A finder never edits; a fixer never reviews its own work; a reviewer is a fresh session. | Fake session records: finder run produces no commits; reviewer session id differs from fixer session id; reviewer tier differs from fixer tier when configured. |
| P-02 | Mechanical checks run before any model judgement. | With a submission that lacks tests, reviewer is never invoked and the unit returns to the fixer (F-134, F-136). |
| P-03 | A rejection is valid only with evidence from the closed category list. | Parser fixture: REWORK with a "might" entry and no file:line produces zero valid entries, and is re-asked once, then accepted with notes. |
| P-04 | Unsure never discards. Only conservative disposition rules drop an item; unsure maps to needs_context. | Triage fixture with probabilities at the boundary: needs_context in every "otherwise" case; no item dropped. |
| P-05 | Infrastructure failures consume no round and no escalation. | Inject a rate-limit error at each stage; assert round count and escalation level unchanged and the job is re-queued identically. |
| P-06 | Failed work escalates; a human sees it only at ladder exhaustion. | Fake fixer fails level 1 and 2; assert level 3 is chosen; exhaust all levels; assert human-queue entry. |
| P-07 | No check is weakened. Changes to tests, assertions, gates, ratchets and baselines in a fix are caught. | Diff fixture removing an assertion: reviewer category weakened-check path and small-fix verify reject. |
| P-08 | Integration is mandatory. No accepted work becomes the base without a full train bar. | Promotion attempt with a failing new test: no promotion, reason logged. |
| P-09 | Every decision is journalled; policy is live. | Each stage writes one ledger line per decision; changing a routing file mid-run changes the next routing decision without restart. |
| P-10 | Routing follows measured numbers. | Benchmark fixture: a model with a better difficulty-adjusted rate gets the next job at that difficulty. |

Extra principles from the blueprint's build section and operations that the rewrite must keep as requirements:

- R-01 (BP 19.2 order): the v1 build order is queue, one fixer, submit check and negative control, one reviewer, rework, CI as integration, ledgers. Finder, dedup, ranking, doctor, root-cause and autoscale come after.
- R-02 (WF 5-6): a session budget per issue is a hard cap, not advice.
- R-03 (WF 8): an integration request never becomes a silent second port.
- R-04 (WF 36, 53): the owner is interrupted only for pipeline-level problems.
- R-05 (BP 18, 9 RM): every change that can break the base is checked by the full bar before it becomes the base.

## 3. Unit state machine

The states come from BP 13 and the `outcome` values in BP 13, plus the WF states (blocked-build, blocked-diagnostic, held, integration pending). Entry and exit are stated per state. Infrastructure failure can happen in any state and returns the unit to the same state with no counter change.

| State | Entry condition | Exit transitions |
| --- | --- | --- |
| `queued` | Unit created by triage, feature intake, a port request, an integration request or a retry. | `fixing` (a lane or slot is free and the unit is next by F-087); `held` (budget exhausted); `deferred` (level 4). |
| `fixing` | A fixer session has started in the job's worktree. | `precheck` (session ended with commits); `retry` (no commits, first time); `escalated` (no commits, second time); `driver-error` (wrapper failed); `no-result` (no report); `blocked-build` (tree preparation failed); infra failure returns to `queued`. |
| `retry` | Session ended with no commits, first time. | `fixing` (one retry with a note); `escalated` (still none). |
| `precheck` | Session with commits; submit check running. | `fixing` (same session, once, with failure list); `negctl` (passed). |
| `negctl` | Submit check passed. | `fixing` (same session, once, on ok=false or build failure with product reverted); `in-qa` (ok true, or none). |
| `in-qa` | Review pending for this attempt. | `accepted` (ACCEPT, ACCEPT-NOTE, ACCEPT-FIXED, CONFIRM); `rework` (REWORK, DISPUTE, rounds left); `escalated` (rounds exhausted); `rejected` (REJECT, which goes to rework or escalation per policy); `feature-verify` (feature code verifier accepted). |
| `feature-verify` | Feature code verifier accepted. | `accepted` (feature verifier accepts); `rework` (feature verifier rejects). |
| `rework` | Evidenced blocking entries exist and rounds remain (at most 4). | `fixing` in the same session (round + 1). |
| `escalated` (level n) | Rounds exhausted, two no-commit sessions, or a rung failed. | `queued` at level n+1; `deferred` at level 4; `parked` for features (tier moves). |
| `deferred` | Level 4 bug. | `queued` at level 1 when the next base is promoted. |
| `parked` | Feature attempt failed at its tier. | `queued` at the next tier; `human-queue` at the top. |
| `accepted` | Review passed (and feature verifier, for features). | `integrating` (merge candidate in the next train). |
| `integrating` | Candidate is in a train being built. | `integrated` (train promoted); `port-pending` (conflict on a bug or a feature conflict); `pinned` (train failed on this merge); `held` (train blocked). |
| `port-pending` | Conflict in a dry run or a pinned revert. | `fixing` as a port unit (a new unit "<id>-port"); `integration-request` (WF 8 case). |
| `integration-request` | Accepted patch conflicts with the train. | `integrating` after promotion of the pinned base; cohort waits up to 24 h (F-184). |
| `integrated` | Train promoted with this merge. | Terminal (final outcome `accept*`). |
| `blocked-build` | Tree preparation fails with an unchanged stamp. | `queued` when checkout, config or dependency stamp changes; autopilot fast-forward (max 2). |
| `blocked-diagnostic` | Diagnostic failed or gave no plan. | `diagnostic` after 6 h (autopilot); kept if the verdict is "blocked" or "split". |
| `held` | Budget exhausted or blocked; logged in held.log. | Operator action or a changed condition; reported in the daily digest. |
| `driver-error` | Driver crashed or returned an unrecognised result. | Terminal until a human acts (final outcome). |
| `no-result` | Session returned no report. | Terminal (final outcome). |
| `build-failed` | Build failed on an integration job. | Requeued in its own queue file (F-183). |

Final outcomes (BP 13): any outcome starting with `accept`, `confirm`, `parked`, `no-result`, `driver-error` or `build-failed`.

## 4. Failure modes seen in production, with the Rust-level mitigation

| # | Symptom | Cause | Rust-level mitigation |
| --- | --- | --- | --- |
| 1 | Fixes bounced for "gates red" | Ratchets are red on purpose; reviewers blamed the fix. | Gate runner returns typed results per item with "new in touched file" flag; reviewer prompt receives only the flagged set (F-142). |
| 2 | Rejections for report wording or "might" | No bar for rejection. | Rejection type is an enum of ten categories; `serde` parse fails for any other value; evidence regex compiled once and checked in code, not prose (F-156, F-157). |
| 3 | Harness could not commit from a linked worktree | Git data lives in the main clone. | Sandbox policy includes the git common dir path as a derived field, computed with `git rev-parse --git-common-dir`; test fixture exercises a linked worktree commit. |
| 4 | Every session of one harness failed in seconds | IPv6 path slow to fall back under a Node default timeout. | Harness adapter sets per-harness env from config; no global env mutation; adapter health check at startup. |
| 5 | An outage burned 4 rounds per job | Connection errors not classed transient. | Error taxonomy is an enum (`Transient`, `Limit`, `Attempt`, `Driver`); only `Attempt` increments round or escalation; a unit test per variant (P-05). |
| 6 | A free model silent all day | Provider stopped serving third-party callers. | Health tracker per model with a rolling success rate; auto-rest and removal from rotation; state is persisted. |
| 7 | A personal harness config cost 148k tokens per turn | Personal MCP servers and skills loaded. | Adapter builds a clean config directory and passes it explicitly; startup refuses if the config dir is the user's default (F-015). |
| 8 | Feature work starved bug work | One session pool for both kinds. | Scheduler uses per-kind semaphores with reserved slots (F-092). |
| 9 | Long sessions killed mid-progress | Wall-clock cap. | Watchdog is an activity monitor over log mtimes and stdout bytes, not elapsed time; 6 h notice only. |
| 10 | A train blocked for 15 hours | Cross-branch breakage the heuristics could not pin. | Doctor path with a typed `Diagnosis` that must name merged branches; checked against the train's merge set before applying (F-206, F-207). |
| 11 | A train reverted innocent merges six times | Test-source pinning applied to a startup crash. | Failure classifier: a common crash exit code across many tests is one crash; pinning is skipped and the stack is read (F-200). Proposed, not built. |
| 12 | `pgrep -f` killed the calling shell | Shell command line matched the pattern. | Kill only by PID after reading `/proc/<pid>/cmdline` exactly; no pattern kill in the codebase (F-044). |
| 13 | Usage-limit pause marked the issue blocked-build | Pause treated as a build failure. | Typed error `Limit` never maps to `blocked-build`; state transition table test (F-022). |
| 14 | Integration build failure duplicated a rework file | Two queue copies for one unit. | Single source of truth per unit: one state file; queue is a view, not a copy (F-183). |
| 15 | Per-issue notifications flooded the owner | Each held issue sent a message. | Notification sink takes a severity; held events go to the digest queue; only pipeline-level events are sent immediately (F-031, F-033). |
| 16 | Housekeeping failure aborted a session's work | Registry update error propagated. | Housekeeping errors are recorded as a non-fatal event with the unit id; the session result is kept (WF 37). |
| 17 | An outside-patch file went unnoticed by QA | Files outside the accepted patch were not reported. | Integration result includes an "outside patch" list; QA brief generated from it (F-141). |
| 18 | A usage-limited review was counted | Cancelled work counted as a result. | Metrics query filters `cancelled` outcomes; a reviewed attempt needs a verdict (F-024). |
| 19 | Merge train OOM-killed | Build parallelism too high. | Job count is read from a state file that the scheduler halves on OOM exit; floor at 2 (F-038). |
| 20 | Reviewers asked for runs on platforms not present | Reviewer scope too wide. | Review prompt template has an explicit "never blocking" section; the classifier of blocking entries rejects platform-only evidence (F-152). |
| 21 | Stale artefacts judged as regressions | Binary or fixture not rebuilt from current source. | Build step records the source hash of the built target; a review runs only if the target's hash matches the unit's head (new requirement, derived from the user's machine convention). |

## 5. Hard-wiring: what is not yet repo-agnostic, and the config that removes it

BP and RM say explicitly that the reference is wired to one repo and one machine (RM 14-19). The table lists each hard-wired item found in the four sources, and the configuration surface that replaces it.

| # | Hard-wired item | Where it is wired | Config key (proposed) |
| --- | --- | --- | --- |
| H-01 | Repository path and its upstream | RM 14-19; BP 4.2 (upstream base commit); PF 3 | `repo.path`, `repo.upstream_base` (optional) |
| H-02 | Base branch and fix-base branch names | BP 3, 11.1 (`FIX-BASE`, `050/m0-train-<N>`) | `repo.base_branch`, `train.branch_pattern` |
| H-03 | Worktree and branch name patterns | BP 7.1 (`bugs/qwen-<id>`, `feat/050-<id>-oc`) | `repo.branch_patterns.{bug,feature,port,integration}` |
| H-04 | Integration worktree name | BP 11 (`zene-cachyos`) | `train.worktree` |
| H-05 | Build command and build target | BP A.6 (`cmake --build build --target zene`), WF; PF 6.1 | `build.command`, `build.targets`, `build.dir` |
| H-06 | Test command and its working dir | BP A.7, PF (ctest from build/tests) | `test.command`, `test.cwd`, `test.focused_pattern` |
| H-07 | Gates script and its per-file rule | BP A.6 (`feature_check.py`), A.7 | `gates.command`, `gates.new_items_only` |
| H-08 | Pre-submit check script | BP 8.1, A.6 (`submit_check.py`) | `submit_check.command` (or built-in checks with a plugin list) |
| H-09 | Rule files the brief condenses | BP A.6 (AGENTS.md, plans/CLAUDE-READ-FIRST.md), A.7 (checklist section 5) | `rules.files[]`, `rules.checklist_section` |
| H-10 | Product description in prompts | BP A.1, A.5 ("Zene Studio 0.5.0 ... C++20, Qt 6, GPLv2") | `product.description`, `product.language`, `product.realtime_rule` |
| H-11 | Finder angles and realtime/undo language | BP 4.3, A.1 | `finder.angles[]` with text per angle |
| H-12 | Known-by-design list | BP A.1 | `finder.known_by_design[]` |
| H-13 | Manifest files and their regeneration | BP A.6 (fork-sources, all-sources, upstream-modifications), WF 40 | `manifests[]` with `regen` command |
| H-14 | Generated doc files allowed to conflict | BP 11.1 step 2 (README, release notes, commands snapshot) | `train.generated_files[]` |
| H-15 | Live-instance snapshot regeneration | BP 11.1 step 4, PF (canary doc figures) | `artefacts[]` with `regen` command |
| H-16 | Review size limits for small fixes | BP 9.4, `QA-FIX.json` | `review.small_fix.{product_lines,product_files,test_lines,test_files,commits}` |
| H-17 | Reviewer platform limits | BP A.7 (Linux only; Qt 5 / MSVC CI) | `review.platform_note` |
| H-18 | Classifier, embedding and finder model names | BP 2, 5 (Clef, nomic-embed, Luna, Ollama at `/v1/systemone`) | `roles.<role>.agent`, `classifier.endpoint` |
| H-19 | Lane roster and tiers | BP 6.3, 10.1, 10.2 (Luna, DeepSeek, MiniMax, Haiku, Sonnet, Opus, Beam, Muse, Sol, Strata) | `lanes[]` with `{name, harness, model, effort, tiers, enabled, max_concurrent}` |
| H-20 | Doctor ladder | BP 11.2 (Sonnet 5.5 high, Muse Spark, Sol, free model, Strata) | `doctor.ladder[]` |
| H-21 | Notification backend (`notify-me` command) | BP 16.2; RM 86 | `notify.backends[]` (already a file in the reference, RM 86-99) |
| H-22 | Filesystem paths of state and the runtime dir | BP 3 (`qwen/`, `research/reviews/...`), WF | `state_dir`, `runs_dir`, `queue_dir`, `logs_dir` |
| H-23 | Service and timer names | BP 3 (`zene-patrol`, `zene-fix`, `zene-qa`, `zene-merge-train`, `zene-usage-monitor`) | `services.*` (none needed if the rewrite supervises itself) |
| H-24 | CI trigger branch and platforms | BP 15, 12.1 (`ci/*`, Qt 5, MSVC) | `ci.adapter`, `ci.trigger_pattern` (optional) |
| H-25 | Sandbox paths | BP 7.3 (write jail set) | `sandbox.write_paths` derived from repo and run dir, plus `sandbox.extra` |
| H-26 | Thresholds (dedup, root cause, cooldown, budgets) | BP App. B | `thresholds.*` with the App. B defaults |
| H-27 | Issue id format | WF 1 (issue IDs, numbered port aliases) | `ids.pattern` |
| H-28 | Owner-specific schedules and holds | BP 17, WF 55, project memory | `schedule.*`, `holds.dir` |
| H-29 | Patch-base and manual-exclude file | BP 11.1 (`MERGE-EXCLUDE.txt`), BP 4 (`research/reviews/...`) | `train.exclude_file` |
| H-30 | Disk and RAM floors | BP 6.4 (4 GB floor); 6 GB and 12 GB game-mode floors from project memory | `resources.ram_floor_gb`, `resources.game_floor_gb` |

## 6. Open questions for the architect

1. **Scope of v1.** Does v1 include root-cause families (F-077), the doctor (F-205 to F-210) and the pairwise ranking (F-074), or are they "after the minimum viable version" in BP 19.2? Each adds a model-dependent component.
2. **Single binary or services.** Does the rewrite run one daemon with supervised tasks, or separate processes per stage as in BP 3? The state must be safe across both.
3. **Harness contract.** What is the minimal adapter trait: start, send, resume, stop, usage, and a structured report? Do Claude Code, Codex, OpenCode and local Ollama all support resume by session id? (BP 7.3, F-114.)
4. **Sandbox on non-Linux.** Landlock is Linux-only (F-011). What does the rewrite do on macOS or Windows: refuse, run without a jail, or use another mechanism?
5. **Classifier interface.** Is the classifier always a model call (F-235), or do we also want a deterministic fallback for dedup, such as embeddings only, when no classifier is configured?
6. **Calibration.** Thresholds (BP App. B) were measured on one repo. Should the rewrite ship a calibration command that builds a gold set (BP 12.2), and refuse to run triage with defaults unless the operator opts in?
7. **Evidence regex.** The regex in BP 9.2 accepts `file.ext:line` and exit-code phrases. Is that enough for non-C++ repos, and do we want a stricter typed evidence form (for example `{file, line}` or `{command, exit_code}`) in the reviewer JSON schema?
8. **Two reviewers vs one.** Is a second reviewer for high-risk paths (F-167) a v1 requirement or a later feature?
9. **Cohort waits.** The 24 h cohort wait (F-184) and the 3 h train cadence (F-189) interact. What is the rewrite's rule when a train and a cohort disagree, and who is told?
10. **Ledgers as the source of truth.** Current state is in per-unit JSON files and JSONL ledgers (BP 3, 14). Does the rewrite use one embedded store (for example SQLite) for state with JSONL as export, or keep files? The choice affects crash safety of F-046 and F-007.
11. **Claim and feature units.** Claims (F-118) and features (F-119) share most of the bug path but have different verdicts and review stages. Should they be one unit type with a kind field, or three types?
12. **Ladder and tier as config.** Escalation ladders (F-172, F-174, F-209) are currently named lanes. Do we model a ladder as an ordered list of lane references, and where does the "human" terminal rung live in config?
13. **Human terminal rung.** The reference has a donation goal at the top of the feature ladder (BP 10.2). For the rewrite, is "human" a generic queue or a notification-plus-hold?
14. **Commit attribution.** Whether the rewrite's own commits carry attribution lines (F-243) is a project policy question, not part of this inventory.
15. **Stale-artefact guard.** The guard in failure mode 21 is not in the four sources; it comes from the operator's machine conventions. Confirm it should be a v1 requirement.
16. **Discovery of repo commands.** F-234 is MAY. Is "ask once and store" enough for issue #1, or must the rewrite infer build and test commands from the repo?
17. **Migration.** Is importing the existing reference queue and ledgers (F-230) a v1 need, or does the rewrite start fresh and keep the old system read-only?
