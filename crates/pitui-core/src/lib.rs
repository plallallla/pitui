//! Pure, runtime-independent data used by Pitui.
//!
//! This crate deliberately has no dependency on `bevy_ecs`, terminal code or
//! the Git executable. It is the value/payload boundary for the Dataset ECS
//! runtime and its adapters.

#![forbid(unsafe_code)]

mod diff;
mod graph;
mod model;

pub use diff::*;
pub use graph::*;
pub use model::*;
