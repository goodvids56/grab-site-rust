//! gs-server: the dashboard for all running grab-site crawls.

use clap::Parser;

/// Serves the grab-site dashboard on GRAB_SITE_INTERFACE (default 127.0.0.1)
/// and GRAB_SITE_PORT (default 29000; may be a comma-separated list).
#[derive(Parser)]
#[command(name = "gs-server", version, about)]
struct Args {}

#[tokio::main]
async fn main() {
    Args::parse();
    std::process::exit(grabsite::server::run().await);
}
