//! tiers.toml: difficulty tiers (`[[tier]]`) and the escalation ladders per unit kind.
//! The terminal rung names "human" and "defer" are allowed in a ladder.

use serde::{Deserialize, Serialize};

use crate::model::{Effort, UnitKind};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct TiersFile {
    pub tier: Vec<Tier>,
    pub ladder: Ladders,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tier {
    pub name: String,
    #[serde(default = "feature_kind")]
    pub kind: UnitKind,
    #[serde(default)]
    pub below: Option<f64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub lanes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Ladders {
    pub feature: Vec<String>,
    pub bug: Vec<String>,
    pub doctor: Vec<String>,
}

fn feature_kind() -> UnitKind {
    UnitKind::Feature
}
