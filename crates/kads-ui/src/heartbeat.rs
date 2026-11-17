//! Heartbeats: the newest time of each thing that must keep happening while KADS runs (D-45). The
//! supervisor cycle writes `kv supervisor.tick`; the others are read from the store. A beat is
//! stale when its age is over the limit in `[reliability.heartbeat]`. A beat that has never
//! happened is not stale, except that `kads doctor` also reports a supervisor pid file with no
//! tick as a problem. Read-only.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::policy::Reliability;
use kads_core::timeutil::fmt_duration;
use kads_store::{Result, Store};
use serde_json::{json, Value};

/// kv key the supervisor writes at the start of every cycle.
pub const TICK_KEY: &str = "supervisor.tick";

/// One heartbeat: when it last happened, how old that is, and whether it is over its limit.
#[derive(Debug, Clone, PartialEq)]
pub struct Beat {
    pub at: Option<DateTime<Utc>>,
    pub age: Option<Duration>,
    pub limit: Duration,
    pub stale: bool,
}

impl Beat {
    fn new(at: Option<DateTime<Utc>>, now: DateTime<Utc>, limit: Duration) -> Beat {
        let age = at.map(|t| now - t);
        let stale = age.is_some_and(|a| a > limit);
        Beat { at, age, limit, stale }
    }

    /// `{at, age_s, stale}`; `at` and `age_s` are null when the beat never happened.
    pub fn to_json(&self) -> Value {
        json!({
            "at": self.at.map(|t| t.to_rfc3339()),
            "age_s": self.age.map(|a| a.num_seconds()),
            "stale": self.stale,
        })
    }

    /// `12m ago`, or `never`.
    pub fn age_text(&self) -> String {
        match self.age {
            Some(a) => format!("{} ago", fmt_duration(a)),
            None => "never".to_string(),
        }
    }
}

/// The five heartbeats, with the names the view model and the doctor use.
#[derive(Debug, Clone, PartialEq)]
pub struct Heartbeat {
    pub last_tick: Beat,
    pub last_session_start: Beat,
    pub last_accept: Beat,
    pub last_train: Beat,
    pub last_quota_sample: Beat,
}

impl Heartbeat {
    /// `(name, beat)` in view-model order.
    pub fn named(&self) -> [(&'static str, &Beat); 5] {
        [
            ("tick", &self.last_tick),
            ("session", &self.last_session_start),
            ("accept", &self.last_accept),
            ("train", &self.last_train),
            ("quota", &self.last_quota_sample),
        ]
    }

    /// `{name: {at, age_s, stale}}`, the `kads.heartbeat` object of the view model.
    pub fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        for (name, beat) in self.named() {
            map.insert(name.to_string(), beat.to_json());
        }
        Value::Object(map)
    }
}

/// Read the five heartbeats at `now`. Limits come from `[reliability.heartbeat]`.
pub fn heartbeat(store: &Store, now: DateTime<Utc>, cfg: &Reliability) -> Result<Heartbeat> {
    let tick = match store.kv_get(TICK_KEY)? {
        Some(text) => DateTime::parse_from_rfc3339(text.trim()).ok().map(|t| t.with_timezone(&Utc)),
        None => None,
    };
    let limits = &cfg.heartbeat;
    Ok(Heartbeat {
        last_tick: Beat::new(tick, now, limits.tick()),
        last_session_start: Beat::new(store.last_session_start(None)?, now, limits.session()),
        last_accept: Beat::new(store.last_accept_at()?, now, limits.accept()),
        last_train: Beat::new(store.last_train_finished()?, now, limits.train()),
        last_quota_sample: Beat::new(store.last_quota_sample_at()?, now, limits.quota()),
    })
}
