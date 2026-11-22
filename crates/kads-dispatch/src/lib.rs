//! Lanes, slots, gates and the why engine.

pub mod admission;
pub mod bands;
pub mod engine;
pub mod explain;
pub mod expr_ctx;
pub mod flow;
pub mod position;
pub mod queue;
pub mod rank;
pub mod select;
pub mod strength;
pub mod world;

pub use engine::{any_tier_takes, evaluate, ranked_candidates, Candidate, Plan, Start, GATES};
pub use explain::{
    clears_text, clears_text_at, plan_json, render_slots, render_unit, render_why, slots_json, slots_view,
    world_summary,
};
pub use world::{Resources, Units, World};
