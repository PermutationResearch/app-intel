//! Local App Store and Google Play intelligence.
//!
//! Observed store fields and modeled download or revenue bands are separate
//! types. The model never invents ad spend.

#![forbid(unsafe_code)]

pub mod ads;
pub mod api;
pub mod apple;
pub mod cli;
pub mod db;
pub mod error;
pub mod estimate;
pub mod google;
pub mod http;
pub mod intel;
pub mod mcp;
pub mod niche;
pub mod present;
pub mod types;
pub mod util;
pub mod whop;

pub use error::Error;
pub use intel::Intel;
pub use types::{AppRecord, ChartEntry, ChartKind, Review, Store};
