//! The prevention loop (spec/STRUCTURE.md item b; seminar: a correction becomes a deterministic check,
//! not one more line of prose).
//!
//! The job reads the audit log over `[prevention] window_days`: review rejections (their blocking
//! findings), failed submit checks and merge-train culprit drops. Each reason is reduced to a
//! normalised fingerprint, so "the realtime rule was broken in FooBar.cpp:120" and "... in Baz.cpp:77"
//! are one class. A class seen `threshold` times files ONE unit asking for an executable check in the
//! product (a lint rule, a test, a gate script) or a safer API, with up to `max_examples` examples
//! attached; it is never a request for a new prose rule. Bounds: at most `max_open` such units are
//! open at once, and a class that has a unit (open or closed) is covered and is not filed again.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitKind};
use kads_core::records::{EventRecord, Unit};
use kads_store::{EventFilter, Store};
use serde_json::{json, Value};

/// `unit.data` key naming the class a prevention unit was filed for.
pub const CLASS_KEY: &str = "prevention_class";
/// Store key prefix: `<prefix><fingerprint>` holds the id of the unit filed for that class.
const COVERED_PREFIX: &str = "prevention.filed.";
const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "not", "from", "has", "have", "does", "did", "when", "which", "this", "that", "was",
    "are", "its",
];
/// Words of a reason that make up its fingerprint.
const FINGERPRINT_WORDS: usize = 7;

/// One recorded correction.
#[derive(Debug, Clone, PartialEq)]
pub struct Correction {
    pub fingerprint: String,
    pub source: &'static str,
    pub unit: String,
    pub text: String,
}

/// The fingerprint of a free-text reason: lower case words, without anything that is specific to one
/// occurrence (paths, line numbers, ids, hashes, numbers), without stop words, the first few joined.
pub fn normalise(text: &str) -> String {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
        .filter(|w| {
            w.len() >= 3
                && w.len() <= 24
                && !w.chars().any(|c| c.is_ascii_digit() || c == '/' || c == ':' || c == '\\')
                && w.chars().all(|c| c.is_alphabetic() || c == '_' || c == '-')
                && !STOP_WORDS.contains(&w.as_str())
        })
        .take(FINGERPRINT_WORDS)
        .collect();
    words.join("-")
}

fn clip(text: &str, max: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    one.chars().take(max).collect()
}

/// Every correction in the audit log since `since`.
pub fn corrections(store: &Store, since: DateTime<Utc>) -> Result<Vec<Correction>> {
    let mut out = Vec::new();
    for e in store.events(&EventFilter { since: Some(since), ..Default::default() })? {
        match e.kind {
            EventKind::Verdict => review_corrections(&e, &mut out),
            EventKind::Gate if e.actor == "check" => check_corrections(&e, &mut out),
            EventKind::Train => train_correction(&e, &mut out),
            _ => {}
        }
    }
    Ok(out)
}

fn review_corrections(e: &EventRecord, out: &mut Vec<Correction>) {
    if e.data.get("unfounded").and_then(Value::as_bool).unwrap_or(false) {
        return;
    }
    let Some(blocking) = e.data.pointer("/rejection/blocking").and_then(Value::as_array) else {
        return;
    };
    for pair in blocking {
        // A (category, entry) pair serialises as a two-element array.
        let (cat, entry) = match pair.as_array() {
            Some(a) if a.len() == 2 => (a[0].as_str().unwrap_or(""), &a[1]),
            _ => continue,
        };
        let what = entry.get("what").and_then(Value::as_str).unwrap_or("");
        let norm = normalise(what);
        if cat.is_empty() || norm.is_empty() {
            continue;
        }
        out.push(Correction {
            fingerprint: format!("review:{cat}:{norm}"),
            source: "review",
            unit: e.unit.clone().unwrap_or_default(),
            text: clip(what, 300),
        });
    }
}

fn check_corrections(e: &EventRecord, out: &mut Vec<Correction>) {
    let notes = e.data.get("notes").and_then(Value::as_str).unwrap_or("");
    for label in e.data.get("failed").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        let norm = normalise(label);
        if norm.is_empty() {
            continue;
        }
        let line = notes.lines().find(|l| l.contains(label)).unwrap_or(label);
        out.push(Correction {
            fingerprint: format!("check:{norm}"),
            source: "check",
            unit: e.unit.clone().unwrap_or_default(),
            text: clip(line, 300),
        });
    }
}

fn train_correction(e: &EventRecord, out: &mut Vec<Correction>) {
    let (Some(culprit), Some(reason)) =
        (e.data.get("culprit").and_then(Value::as_str), e.data.get("reason").and_then(Value::as_str))
    else {
        return;
    };
    let norm = normalise(reason);
    if norm.is_empty() {
        return;
    }
    out.push(Correction { fingerprint: format!("train:{norm}"), source: "train", unit: culprit.to_string(), text: clip(reason, 300) });
}

/// The goal text of the unit filed for a class.
fn goal(class: &str, seen: &[&Correction], window_days: u32, max_examples: usize) -> String {
    let mut s = format!(
        "The pipeline corrected the same mistake {} times in the last {window_days} days (class `{class}`). Corrections that \
         recur are cheaper to prevent than to repeat. Add an executable check to the product that fails when this mistake is \
         made: a lint rule, a test, or a gate script registered with the existing gates; or change an API so the mistake cannot \
         be written. Do not add a prose rule to AGENTS.md or to a prompt.\n\nDone means: the check fails on the first example \
         below (or on a minimal reproduction of it) and passes on the corrected code, and the full gates still pass. Leave a \
         proof manifest as usual.\n\nExamples (source, unit, reason):\n",
        seen.len()
    );
    for c in seen.iter().take(max_examples) {
        s.push_str(&format!("- {}, {}: {}\n", c.source, c.unit, c.text));
    }
    s
}

/// Run the job once. Returns the one-line summary the schedule records.
pub fn run(store: &mut Store, cfg: &ConfigSet, now: DateTime<Utc>) -> Result<String> {
    let p = &cfg.policy.prevention;
    if !p.enabled {
        return Ok("prevention is off ([prevention] enabled = false)".to_string());
    }
    let open = store
        .list_units()?
        .iter()
        .filter(|u| u.data.get(CLASS_KEY).is_some() && u.status.is_open())
        .count();
    let room = (p.max_open as usize).saturating_sub(open);
    let found = corrections(store, now - Duration::days(i64::from(p.window_days)))?;
    let mut classes: BTreeMap<&str, Vec<&Correction>> = BTreeMap::new();
    for c in &found {
        classes.entry(c.fingerprint.as_str()).or_default().push(c);
    }
    // Most frequent first, so a full `max_open` goes to the worst classes.
    let mut due: Vec<(&str, Vec<&Correction>)> =
        classes.into_iter().filter(|(_, v)| v.len() >= p.threshold.max(1) as usize).collect();
    due.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(b.0)));
    let mut filed = Vec::new();
    let mut covered = 0usize;
    for (class, seen) in due {
        if store.kv_get(&format!("{COVERED_PREFIX}{class}"))?.is_some() {
            covered += 1;
            continue;
        }
        if filed.len() >= room {
            continue;
        }
        let id = (1u32..)
            .map(|n| format!("{}-{n}", p.id_prefix))
            .find(|id| store.get_unit(id).ok().flatten().is_none())
            .expect("an unused unit id exists");
        let mut unit = Unit::new(&id, UnitKind::Feature, format!("Prevent a recurring correction: {class}"), now);
        if !p.tier.is_empty() {
            unit.tier = Some(p.tier.clone());
        }
        let text = goal(class, &seen, p.window_days, p.max_examples as usize);
        unit.data = json!({
            "goal": text,
            "text": text,
            CLASS_KEY: class,
            "occurrences": seen.len(),
            "examples": seen.iter().take(p.max_examples as usize).map(|c| json!({"source": c.source, "unit": c.unit, "text": c.text})).collect::<Vec<_>>(),
        });
        store.upsert_unit(&unit)?;
        store.kv_set(&format!("{COVERED_PREFIX}{class}"), &id, now)?;
        store.append_event(
            &EventRecord::new(EventKind::Housekeeping, "prevention", format!("filed {id} for the recurring class {class}"))
                .at(now)
                .unit(id.as_str())
                .data(json!({"class": class, "occurrences": seen.len()})),
        )?;
        filed.push(id);
    }
    Ok(format!(
        "{} correction(s) in {} day(s); {} class(es) due, {} covered; filed {}{} ({} open of {})",
        found.len(),
        p.window_days,
        filed.len() + covered,
        covered,
        filed.len(),
        if filed.is_empty() { String::new() } else { format!(": {}", filed.join(", ")) },
        open + filed.len(),
        p.max_open
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kads_core::config::policy::PreventionCfg;
    use std::path::Path;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-18T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn cfg(p: PreventionCfg) -> ConfigSet {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
        let mut c = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("example config rejected: {e:?}"));
        c.policy.prevention = p;
        c
    }

    fn on() -> PreventionCfg {
        PreventionCfg { enabled: true, ..PreventionCfg::default() }
    }

    fn reject(store: &Store, unit: &str, what: &str, at: DateTime<Utc>) {
        store
            .append_event(
                &EventRecord::new(EventKind::Verdict, "review", "review rework")
                    .at(at)
                    .unit(unit)
                    .data(json!({"decision": "rework", "unfounded": false,
                        "rejection": {"blocking": [["realtime", {"category": "realtime", "what": what, "evidence": "x.cpp:1"}]]}})),
            )
            .unwrap();
    }

    #[test]
    fn a_reason_loses_what_is_specific_to_one_occurrence() {
        let a = normalise("The audio callback allocates in FooBar.cpp:120 (see src/core/FooBar.cpp)");
        let b = normalise("the audio callback allocates in Baz.cpp:77 (see src/core/Baz.cpp)");
        assert_eq!(a, b);
        assert!(a.starts_with("audio-callback-allocates"), "{a}");
        assert_eq!(normalise("12345 /x/y"), "");
    }

    #[test]
    fn a_class_that_recurs_files_one_unit_and_is_not_filed_again() {
        let mut store = Store::open_in_memory().unwrap();
        let c = cfg(on());
        for (i, f) in ["A.cpp:1", "B.cpp:2", "C.cpp:3"].iter().enumerate() {
            reject(&store, &format!("U{i}"), &format!("callback allocates memory in {f}"), t0() - Duration::days(1));
        }
        let first = run(&mut store, &c, t0()).unwrap();
        assert!(first.contains("filed 1: PREVENT-1"), "{first}");
        let u = store.get_unit("PREVENT-1").unwrap().unwrap();
        assert_eq!(u.kind, UnitKind::Feature);
        assert!(u.data["goal"].as_str().unwrap().contains("Do not add a prose rule"));
        assert_eq!(u.data["examples"].as_array().unwrap().len(), 3);
        let second = run(&mut store, &c, t0()).unwrap();
        assert!(second.contains("1 covered") && second.contains("filed 0"), "{second}");
        assert!(store.get_unit("PREVENT-2").unwrap().is_none());
    }

    #[test]
    fn below_the_threshold_or_outside_the_window_nothing_is_filed() {
        let mut store = Store::open_in_memory().unwrap();
        let c = cfg(on());
        reject(&store, "U1", "callback allocates memory", t0() - Duration::days(1));
        reject(&store, "U2", "callback allocates memory", t0() - Duration::days(1));
        reject(&store, "U3", "callback allocates memory", t0() - Duration::days(30));
        assert!(run(&mut store, &c, t0()).unwrap().contains("filed 0"));
        assert!(store.list_units().unwrap().is_empty());
    }

    #[test]
    fn at_most_max_open_units_are_open_at_once() {
        let mut store = Store::open_in_memory().unwrap();
        let c = cfg(PreventionCfg { max_open: 1, ..on() });
        for what in ["callback allocates memory", "mutex locked inside render"] {
            for i in 0..3 {
                reject(&store, &format!("U{i}"), what, t0() - Duration::days(1));
            }
        }
        run(&mut store, &c, t0()).unwrap();
        assert_eq!(store.list_units().unwrap().len(), 1);
        run(&mut store, &c, t0()).unwrap();
        assert_eq!(store.list_units().unwrap().len(), 1, "the second class waits for room");
    }

    #[test]
    fn failed_checks_count_and_off_files_nothing() {
        let mut store = Store::open_in_memory().unwrap();
        for i in 0..3 {
            store
                .append_event(
                    &EventRecord::new(EventKind::Gate, "check", "submit check failed")
                        .at(t0())
                        .unit(format!("U{i}").as_str())
                        .data(json!({"check": "submit", "failed": ["registered in fork-sources.txt"], "notes": "- registered in fork-sources.txt: missing"})),
                )
                .unwrap();
        }
        assert!(run(&mut store, &cfg(PreventionCfg::default()), t0()).unwrap().contains("off"));
        assert!(store.list_units().unwrap().is_empty());
        run(&mut store, &cfg(on()), t0()).unwrap();
        let u = store.get_unit("PREVENT-1").unwrap().unwrap();
        assert!(u.data[CLASS_KEY].as_str().unwrap().starts_with("check:"));
    }
}
