//! Workflow pack loader, validation, expansion and binding evaluation.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod asks;
mod binding;
mod check;
mod document;
mod error;
mod expand;
pub mod expr;
mod graph;
pub mod json;
mod load;
mod model;
mod read;
mod settings;
mod wiring;
pub mod yaml;

pub use asks::asks_schema;
pub use check::{Finding, Severity, check};
pub use document::{Group, PackDocument};
pub use error::LoadError;
pub use graph::{GraphContext, Slot, graph};
pub use load::load;
pub use model::*;
pub use read::input_env_key;
pub use settings::setting_value;
pub use wiring::{
    Overrides, Project, Route, SettingValue, StageOverride, Start, StartTrigger, Wiring,
    start_name, wire,
};
