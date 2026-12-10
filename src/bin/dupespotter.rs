//! dupespotter: a developer tool for the duplicate page detector.
//!
//! With one URL, fetch it (cached in ./cache) and print its body. With two,
//! print how the bodies differ after duplicate-detection processing.

use std::io::Write;

use grabsite::dupespotter::{CACHE_DIR, compare_unprocessed_bodies, get_body};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Err(e) = std::fs::create_dir_all(CACHE_DIR) {
        eprintln!("cannot create {CACHE_DIR}: {e}");
        std::process::exit(1);
    }
    let result = match args.len() {
        2 => get_body(&args[1]).map(|body| {
            let _ = std::io::stdout().write_all(&body);
        }),
        3 => get_body(&args[1]).and_then(|b1| {
            let b2 = get_body(&args[2])?;
            print!(
                "{}",
                compare_unprocessed_bodies(&b1, &b2, &args[1], &args[2])
            );
            Ok(())
        }),
        _ => {
            eprintln!("usage: dupespotter URL [URL2]");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
