//! Keys that are written but have no effect in the configured mode (D-120). Each is a load warning
//! (`kads config check`, `kads doctor` rule `config`), never an error, so an old file still loads.
//!
//! Verified against the readers on 2026-11-21 (single queue, D-88, with bands, D-95):
//!
//! | key | single queue | where it is (not) read |
//! |---|---|---|
//! | lane `max_pct` | dead | engine `fix_survivors` and `explain` skip it when `single`; `tier_admits` only for untiered units, which single mode admits anyway |
//! | lane `urgent_only` | half dead | no longer filters units (`!single` guard); still lifts the account brake (`kads-quota` `admit(urgent)`) |
//! | `[global] reserved` | dead | `gate_global_cap` reads it only when not `single` |
//! | lane `any_tier` with no `tiers` | dead in every mode | an empty tier list admits every tier before `any_tier` is asked |
//! | lane `kind` | live | banded lanes filter by it (`effective_kind`), `ci_watch` finds CI lanes by it, `when` reads `lane.kind` |
//! | lane `tiers` | live | `tier_admits` still filters tiered units in single mode |
//! | `[any_tier] tiers` | live | read by lanes with both `any_tier` and a `tiers` list |
//!
//! The live keys are not warned about. A `when` fallback lane outside the bands is also named here:
//! it should say it is the overflow band (`flags = ["overflow"]`, D-121).

use super::ConfigSet;

/// The flag that marks a lane as the overflow band (D-121): a fallback lane that runs only when its
/// `when` holds, after every banded lane, in no band's share.
pub const OVERFLOW_FLAG: &str = "overflow";

/// Warnings for keys that are set but not read in the configured mode, one per key.
pub fn warnings(set: &ConfigSet) -> Vec<String> {
    let mut out = Vec::new();
    let lanes = &set.lanes.lane;
    // Enabled lanes only: a disabled lane's dead key does nothing until the lane is enabled, and
    // then it is named here (lanes kept for later, e.g. in lanes.d/disabled.toml, stay quiet).
    let names = |pred: &dyn Fn(&super::Lane) -> bool| -> Vec<String> {
        lanes.iter().filter(|l| l.enabled && pred(l)).map(|l| l.name.clone()).collect()
    };
    let single = set.policy.queue.single();
    if single {
        let max_pct = names(&|l| l.max_pct.is_some());
        if !max_pct.is_empty() {
            out.push(format!(
                "lanes.toml: max_pct is set on {} enabled lane(s) ({}) but is not read in single-queue mode \
                 (policy.toml [queue] mode = \"single\"); remove it (deprecated, D-120)",
                max_pct.len(),
                max_pct.join(", ")
            ));
        }
        let urgent = names(&|l| l.urgent_only);
        if !urgent.is_empty() {
            out.push(format!(
                "lanes.toml: urgent_only is set on {} enabled lane(s) ({}); in single-queue mode it no longer \
                 limits the lane to urgent units, it only lets the lane start past an account brake; \
                 remove it unless that is wanted (deprecated, D-120)",
                urgent.len(),
                urgent.join(", ")
            ));
        }
        if !set.policy.global.reserved.is_empty() {
            let keys: Vec<&str> = set.policy.global.reserved.keys().map(String::as_str).collect();
            out.push(format!(
                "policy.toml: [global] reserved ({}) is not read in single-queue mode; remove it \
                 (deprecated, D-120)",
                keys.join(", ")
            ));
        }
    }
    let idle_any = names(&|l| l.any_tier && l.tiers.is_empty());
    if !idle_any.is_empty() {
        out.push(format!(
            "lanes.toml: any_tier = true on {} enabled lane(s) with no tiers list ({}) has no effect: an \
             empty list already takes every tier; remove it (D-120)",
            idle_any.len(),
            idle_any.join(", ")
        ));
    }
    if set.bands_on() {
        let fallback = names(&|l| {
            !l.when.trim().is_empty() && l.band.is_none() && !l.has_flag(OVERFLOW_FLAG)
        });
        if !fallback.is_empty() {
            out.push(format!(
                "lanes.toml: {} enabled lane(s) with a `when` and no band ({}) take every band's units; \
                 mark a fallback lane as the overflow band with flags = [\"{OVERFLOW_FLAG}\"] (D-121)",
                fallback.len(),
                fallback.join(", ")
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::from_sources;
    use std::collections::BTreeMap;
    use std::path::Path;

    const REPO: &str = "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n";
    const PROVIDERS: &str = "[[provider]]\nname = \"fake\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m\"\nprovider = \"fake\"\n";

    fn load(lanes: &str, policy: &str) -> ConfigSet {
        let sources: BTreeMap<String, String> = [
            ("repo.toml", REPO),
            ("providers.toml", PROVIDERS),
            ("lanes.toml", lanes),
            ("policy.toml", policy),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        from_sources(Path::new("."), &sources).unwrap_or_else(|e| panic!("{e:#?}"))
    }

    const LANES: &str = "\
[[lane]]
name = \"a\"
runner = { model = \"m\" }
max_pct = 0.5
urgent_only = true
any_tier = true
";

    #[test]
    fn single_queue_names_each_dead_key_once() {
        let set = load(LANES, "[queue]\nmode = \"single\"\n[global]\nreserved = { bug = 1 }\n");
        let w = warnings(&set);
        assert!(w.iter().any(|m| m.contains("max_pct is set on 1 enabled lane(s) (a)")), "{w:#?}");
        assert!(w.iter().any(|m| m.contains("urgent_only is set on 1 enabled lane(s) (a)")), "{w:#?}");
        assert!(w.iter().any(|m| m.contains("[global] reserved (bug)")), "{w:#?}");
        assert!(w.iter().any(|m| m.contains("any_tier = true on 1 enabled lane(s)")), "{w:#?}");
        // The load warnings carry them too.
        assert!(set.warnings.iter().any(|m| m.contains("D-120")));
    }

    #[test]
    fn split_queue_reads_max_pct_urgent_only_and_reserved() {
        let set = load(LANES, "[global]\nreserved = { bug = 1 }\n");
        let w = warnings(&set);
        assert!(!w.iter().any(|m| m.contains("max_pct") || m.contains("urgent_only") || m.contains("reserved")), "{w:#?}");
    }

    #[test]
    fn any_tier_without_a_tier_list_is_named() {
        let lanes = "[[lane]]\nname = \"a\"\nrunner = { model = \"m\" }\nany_tier = true\ntiers = []\n";
        assert!(warnings(&load(lanes, "")).iter().any(|m| m.contains("any_tier")));
    }

    #[test]
    fn a_disabled_lane_is_not_named() {
        let lanes = LANES.replace("name = \"a\"", "name = \"a\"\nenabled = false");
        let w = warnings(&load(&lanes, "[queue]\nmode = \"single\"\n"));
        assert!(w.is_empty(), "{w:#?}");
    }
}
