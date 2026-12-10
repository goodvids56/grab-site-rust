//! gs-dump-urls: print the URLs of one crawl status from a wpull.db file.

use std::path::PathBuf;

use clap::Parser;

/// Dumps URLs of a particular crawl status from a wpull.db file.
#[derive(Parser)]
#[command(name = "gs-dump-urls", version, about)]
struct Args {
    /// The path to the wpull.db file.
    wpull_db_file: PathBuf,
    /// The crawl status of the URLs to print.
    #[arg(value_parser = grabsite::db::Status::ALL)]
    status: String,
}

fn main() {
    let args = Args::parse();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    if let Err(e) = grabsite::dump_urls::dump_urls(&args.wpull_db_file, &args.status, &mut out) {
        // A closed pipe (e.g. piping into head) is not an error.
        if e.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
        {
            std::process::exit(0);
        }
        eprintln!("{e}");
        std::process::exit(1);
    }
}
