//! OneSync synchronization engine.
//!
//! See `docs/02-architecture-and-roadmap.md` for the design and the data safety rules.

pub mod actions;
pub mod activation;
pub mod background;
pub mod check;
pub mod cli;
pub mod config;
pub mod db;
pub mod direct;
pub mod edition;
pub mod engine;
pub mod error;
pub mod exec;
pub mod filter;
pub mod i18n;
pub mod locks;
pub mod log;
pub mod model;
pub mod once;
pub mod plan;
pub mod queue;
pub mod registry;
pub mod scan;
pub mod schedule;
pub mod secret;
pub mod service;
pub mod session;
pub mod shadow;
pub mod storage;
pub mod transfer;
pub mod vars;
pub mod versioning;
pub mod watch;

pub use error::{Error, Result};
pub use i18n::Text;
