//! grab-site: crawl one or more URLs into WARC files.

fn main() {
    let (args, explicit) = match grabsite::cli::parse_from(std::env::args_os()) {
        Ok(parsed) => parsed,
        Err(e) => e.exit(),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let code = if args.gui {
        runtime.block_on(grabsite::gui::run(&args))
    } else {
        runtime.block_on(grabsite::setup::main(args, explicit))
    };
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    std::process::exit(code);
}
