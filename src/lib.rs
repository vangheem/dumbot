//! dumBot: bots on the left, the selected bot's markdown in the middle, and its opencode runs
//! on the right. Bots wake on their own schedules while the app runs, each in its own Docker
//! container.
//!
//! Built without the `gui` feature it's only the command line, which is what runs inside
//! bots' containers (`dumbot wake`, `dumbot shell`).
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

pub mod api;
#[cfg(feature = "gui")]
pub mod app;
pub mod appbundle;
pub mod artifacts;
pub mod bots;
pub mod browser;
pub mod cli;
pub mod container;
pub mod context;
pub mod env;
pub mod mcp;
pub mod messages;
pub mod opencode;
pub mod remote;
pub mod schedule;
pub mod server;
pub mod services;
pub mod store;
pub mod transport;
pub mod update;
pub mod users;
pub mod view;
