//! nvproxy — a lightweight NVIDIA-compatible AI agent gateway.
//!
//! This library exposes the building blocks (config, state, adapters,
//! providers, routes) so they can be unit- and integration-tested. The binary
//! in `main.rs` wires them together into a running server.

pub mod adapters;
pub mod app;
pub mod cli;
pub mod config;
pub mod errors;
pub mod middleware;
pub mod providers;
pub mod proxy;
pub mod routes;
pub mod shutdown;
pub mod state;
pub mod storage;

pub use config::Config;
pub use errors::Error;
pub use state::AppState;
