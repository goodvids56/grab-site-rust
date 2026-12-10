//! grab-site: the archivist's web crawler.
//!
//! The library holds everything the binaries share: the crawl engine
//! (HTTP fetching, link extraction, the on-disk URL queue and the WARC
//! writer), the grab-site specific crawl policy (ignores, control files,
//! duplicate page detection), the dashboard server, and the `--gui` page.

pub mod assets;
pub mod cli;
pub mod console;
pub mod control;
pub mod cookies;
pub mod crawler;
pub mod dashboard_client;
pub mod db;
pub mod dump_urls;
pub mod dupes;
pub mod dupespotter;
pub mod gui;
pub mod http;
pub mod ia;
pub mod ignores;
pub mod links;
pub mod server;
pub mod setup;
pub mod urls;
pub mod util;
pub mod warc;

pub use util::*;

/// The grab-site version, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
