//! Project inspection and orchestration for dev-build-hub.

pub mod activity;
pub mod artifacts;
pub mod config;
pub mod detect;
pub mod engine;
pub mod github;
pub mod model;
pub mod onboard;
pub mod r2;
pub mod secrets;

mod process;

pub use engine::StratosEngine;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
