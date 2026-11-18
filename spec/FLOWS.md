# Writing flows (D-86)

A guide for agents who write or change `flows.toml`. The code is `crates/kads-core/src/prove/`
(`mod.rs`: the language, `check.rs`: the search). The worked example is
`examples/flows/terra-train.toml`; read it next to this page.

## What a flow is

A flow describes the automation as a few kinds of thing (units, findings, a train) that move between
states side by side. The checker visits every state the rules can reach, in every order, and then
either proves each law or prints the shortest run that breaks it. Every variable has a fixed range,
so the search is complete: a law that passes cannot be broken by any order of events the rules allow.

It is a proof about the rules as written. It says nothing about whether a model fixes a bug well or
a build passes.

## The five tables

### `[flow]` (optional)

| Key | Meaning |
| --- | --- |
| `name` | Name shown in the report. `kads prove` uses the file path when it is empty. |
| `max_states` | Stop with a `too-large` finding (nothing proved) past this many states. `0` or unset means 400,000. |
| `note` | Free text. |

### `[[var]]`: a shared variable

| Key | Meaning |
| --- | --- |
| `name` | No dot; not `self` or `count`; not the name of a process. |
| `values` | Named values, e.g. `["free", "held"]`. Give this or `range`, not both. |
| `range` | Whole numbers `[low, high]`, both ends included; at most 1,001 values, inside -32768..32767. |
| `init` | Starting value. Unset: the first of `values`, or the low end of `range`. |
| `note` | Free text. |

### `[[process]]`: a kind of thing

| Key | Meaning |
| --- | --- |
| `name` | No dot; not `self` or `count`. |
| `count` | Instances that run side by side, 1 to 8. Unset means 1. |
| `states` | The states, in order. Must not be empty. |
| `init` | Starting state of every instance. Unset: the first of `states`. |
| `rest` | States an instance may stay in for ever. Required, at least one. |
| `vars` | Counters each instance carries: `{ fails = [0, 2] }`. They start at the low end. A counter cannot be called `state`. |
| `note` | Free text. |

### `[[rule]]`: one thing that can happen

| Key | Meaning |
| --- | --- |
| `name` | Required and unique; it is what a counterexample prints. |
| `process` | The process whose instance this rule moves. With `count` > 1 the rule is tried for each instance on its own. Unset: a rule about shared variables only (then `from`, `to` and `on` are not allowed). |
| `from` | A state or a list of states the instance must be in. Unset means any. |
| `to` | The state the instance moves to. Unset means it stays. |
| `when` | Condition (see below). Empty means always. |
| `on` | The event this rule answers. Used only by the contradiction check. |
| `set` | Other changes, `name = value`. A value is a number, a named value, `"+n"` / `"-n"` (add to a counter), or `"=name"` (copy another variable; both must be counters, or both have the same named values in the same order). A count cannot be set. |
| `move` | `[{ process = "unit", from = "accepted", to = "merged" }]`: every instance of that process in `from` goes to `to` at once. |
| `fair` | `true` (default): if the rule stays possible, it does happen in the end. `false`: it may never happen. See "Fairness". |
| `note` | Free text. |

A rule must change something: it needs a `to`, a `set` or a `move`.

Every effect reads the state from before the rule, so `set = { x = "=y", y = "=x" }` swaps. When two
effects touch the same slot, `move` applies first, then `to`, then `set`.

### `[[law]]`: something every run must respect

| Key | Meaning |
| --- | --- |
| `name` | Required. |
| `never` | A condition no reachable state may satisfy. |
| `always_possible` | A condition that, from every reachable state, can still be reached. |
| `leads_to` | `{ when = "...", then = "..." }`: whenever `when` holds, `then` is certain to follow on every fair run. |
| `note` | Free text. |

Exactly one of `never`, `always_possible`, `leads_to`.

## Conditions

The language is the one `when` fields use elsewhere in KADS (`crates/kads-core/src/expr.rs`):
`and`, `or`, `not`, parentheses, `==`, `!=`, `<`, `<=`, `>`, `>=`, `in [..]`, `starts_with`,
strings in `"..."` or `'...'`, numbers, `true` and `false`. There is no arithmetic: write
`fixing < 2`, never `fixing + 1 <= 2`.

Names a condition can read:

| Name | Reads |
| --- | --- |
| `fixing` | A `[[var]]`. |
| `self.state`, `self.fails` | The instance the rule moves. Rules with a `process` only; never in a law. |
| `train.state`, `train.<counter>` | A process with one instance. |
| `finding.1.state`, `finding.1.fails` | Instance 1 of a process with several (numbered from 1). `finding.state` is an error. |
| `count.finding.open` | How many instances of `finding` are in state `open`. |

Two mistakes are caught when the file compiles, not left to make a condition silently false: an
unknown name, and a string compared (`==`, `!=`, `in`) with a named variable or a state that is not
one of its values (`train.state == "sweping"`).

## What is checked with no law written

| Check (as printed) | Finding name | Meaning |
| --- | --- | --- |
| no counter leaves its range | `overflow` | No rule pushes a variable or counter out of its range. Add a `when` that stops it. |
| no two rules contradict | `contradiction` | Two rules with the same `on`, for the same instance, never both apply with different results. Same result is fine. |
| nothing gets stuck | `deadlock` | No reachable state where no rule changes anything while some instance is not at rest. |
| everything can always come to rest | `settle` | From every reachable state, a state with every instance at rest can still be reached. Not judged once a deadlock is found. |
| every rule can fire | `dead-rule` | Each rule applies in at least one reachable state. |
| every state can be reached | `dead-state` | Each state of each process is reached by some instance. |

So a flow with no laws already reports `all 6 checks hold` or what breaks. Each law adds one more.

## The three laws, from the Terra example

```toml
[[law]]
name = "one review at a time"
never = "count.finding.reviewing > 0 and count.bug.reviewing > 0"

[[law]]
name = "the train can always run again"
always_possible = 'train.state == "sweeping"'

[[law]]
name = "a sweep always ends"
leads_to = { when = 'train.state == "sweeping"', then = 'train.state == "idle"' }
```

- `never` is about single states: a bad combination that must not happen.
- `always_possible` is about getting stuck in a corner: some path out must always exist. It does not
  say that path is taken.
- `leads_to` says the good thing will happen, however the unfair rules behave. It is the only check
  that uses fairness.

## Reading a counterexample

Take the example and remove "findings go first" (`count.finding.open == 0` in `bug: start fix`).
`kads prove` then prints:

```text
  BROKEN  an open finding is always picked up [leads-to]: the `when` condition holds and the `then` condition need never follow
          shortest run, from the start:
           1. bug: start fix (bug.1): fixing: 0 -> 1; bug.1: queued -> fixing
           ...
           6. sweep finds a problem (finding.1): finding.1: none -> open
           7. sweep finds a problem (finding.2): finding.2: none -> open
           8. sweep ends (train): train: sweeping -> idle
          then: the run can go round for ever: finding: start fix (finding.2) -> bug: start fix (bug.2) -> ...
```

- First line: the law, the check in brackets, what is wrong.
- Each step: the rule, the instance it moved in brackets, then every variable that changed
  (`slot: before -> after`). `nothing changes` means the rule moved nothing.
- The run is the shortest from the start state. For `leads_to` it is the shortest run that passes a
  state where `when` holds and then stays out of `then`. An empty run means the start state itself.
- `then:` says what happens next. For a deadlock it is `nothing can ever happen again`. For `leads_to`
  it is either a loop that a fair run can repeat for ever (every fair rule in it is either taken or not
  possible somewhere on the loop) or `nothing more is certain to happen; only rules marked
  fair = false apply: ...`.

Here finding.2 and bug.2 keep the two lanes busy in turn, so finding.1 never gets a lane.

`dead-rule` and `dead-state` findings have no run; the message names the rule or state.

## Fairness

A run is fair when every rule marked fair that stays possible is taken in the end. This is weak
fairness, and it is judged per rule and per instance (`finding: start fix` for finding.1 is one, for
finding.2 another). Consequences:

- A run may stop in a state only when no fair rule applies there. So a job waiting on a rule marked
  `fair = false` may wait for ever, and `leads_to` breaks.
- A rule that is possible only now and then can be passed over for ever. Two workers sharing one lock:
  worker 1 can acquire only while the lock is free, worker 2 can take it every time, and
  `leads_to = { when = 'worker.1.state == "idle"', then = 'worker.1.state == "busy"' }` breaks with
  `acquire (worker.2) -> release (worker.2)`. That is a real starvation; fix it with a priority in the
  rules (as "findings go first" does), not by changing the law.

Write `fair = false` for anything that may never happen: a person stepping in (`owner releases a held
finding`), new work arriving (`new bug arrives`), an outside result that may never come (`sweep finds a
problem`). Leaving such a rule fair makes `leads_to` laws pass by assuming the event always comes.
Do not mark a rule unfair to make a law pass.

## Keeping the state count small

The state count is roughly the product of every variable's range and every instance's states, so it
grows fast. The Terra example has 49,842 states with two findings, two bugs and a train.

- Use `count = 2` for things that run side by side. Two instances already show every interleaving of
  two pieces of work; a third rarely finds anything new and multiplies the states.
- Give counters the smallest range that matters: `[0, 2]` for "failed twice", not `[0, 10]`.
- Model a lane pool as one shared counter (`fixing` in `[0, 2]`), not as a process per lane.
- Leave out what does not change where work can go: prices, quotas, schedules, tiers.
- Past `max_states` the result is `too-large` and nothing is proved. Shrink the flow before raising
  `max_states`.

## Limits

- It proves that the rules are consistent with each other and with the laws. It does not prove that
  models behave, that builds pass, or that the code does what the rules say.
- The live configuration is also written out as a flow (`crates/kads-core/src/prove/derive.rs`), and
  `kads prove` with no file and `kads doctor` check it. That translation covers the pipeline steps and
  their outcomes, each step's round limit, whether anything is switched on to run each step, the
  sweep gate in enforce mode, and intake (D-89: a work item may be dropped at its entry step as a
  duplicate or a refusal; a may, never a must), and `[self_heal]` (the autopilot may send a held unit back to the work step; a may, never a must, so no law may rely on it). Nothing else: everything else you want proved goes in `flows.toml` by hand.
- A flow is a hand-written model. When the code changes, the flow does not follow on its own.

## Workflow

1. Edit `flows.toml` in the instance home, next to the other config files (or a file of your own for a
   first try).
2. Run `kads prove` (the live configuration and the home's `flows.toml`) or `kads prove FILE`. Exit 0
   means `all N checks hold`; exit 1 means something is broken or the flow does not compile.
   `--show` prints the flow being proved and stops; `--json` prints the reports as JSON.
3. Fix the rules (or the law, if the law was wrong) until it passes.
4. Config load proves `flows.toml` too. Any finding, including a dead rule or dead state, is a config
   error in `flows.toml` carrying the run, so `kads config check` fails and the config is refused.
   With no `flows.toml` nothing changes. Because the config does not load, `kads prove` with no FILE
   then stops with that same config error (it carries the run); use `kads prove FILE` while editing.

`kads doctor` adds a `flow-proof` warning when the live configuration, written as a flow, breaks any
check or law other than dead rule and dead state, when the translation has a note such as a step
nothing runs, or when it could not be written as a flow. The live flow is not proved at config load.
