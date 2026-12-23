//! gs-ia-upload: save archive.org keys, or upload files to an archive.org item.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use grabsite::cli::IaArgs;
use grabsite::ia;

/// Uploads WARCs (or any files) to archive.org, and saves the archive.org keys
/// that grab-site --upload-to-ia uses.
#[derive(Parser)]
#[command(name = "gs-ia-upload", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Log in to archive.org with your email address and password, and save
    /// your account's S3 keys to an ia.ini file (the format of the `ia`
    /// tool), where grab-site and gs-ia-upload find them.  The password is
    /// read from IA_PASSWORD, or asked for.
    Login {
        /// Your archive.org email address (default: IA_EMAIL, or asked for).
        #[arg(long, value_name = "EMAIL")]
        email: Option<String>,
        /// Save the keys to this file (default: IA_CONFIG_FILE, or
        /// ~/.config/internetarchive/ia.ini).
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,
    },
    /// Upload files into an archive.org item, creating it if needed.  The
    /// --ia-* options are the same as grab-site's; --ia-item is required, and
    /// {date} is today's date.
    Upload {
        #[command(flatten)]
        ia: IaArgs,
        /// The files to upload, in order.
        #[arg(value_name = "FILE", required = true)]
        files: Vec<PathBuf>,
    },
}

fn prompt_line(prompt: &str) -> std::io::Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

/// Ask for a password without showing it. Without a terminal to ask on (in the
/// Android app's command line, or with input from a pipe), read a line of stdin.
fn prompt_password(prompt: &str) -> std::io::Result<String> {
    #[cfg(unix)]
    if std::fs::File::open("/dev/tty").is_err() {
        return prompt_line(prompt);
    }
    rpassword::prompt_password(prompt)
}

async fn login(email: Option<String>, config: Option<PathBuf>) -> Result<(), String> {
    let path = config
        .or_else(ia::default_config_path)
        .ok_or("cannot find your home directory; give --config FILE")?;
    let email = match email.or_else(|| std::env::var("IA_EMAIL").ok()) {
        Some(e) if !e.trim().is_empty() => e,
        _ => prompt_line("archive.org email address: ").map_err(|e| e.to_string())?,
    };
    let password = match std::env::var("IA_PASSWORD") {
        Ok(p) if !p.is_empty() => p,
        _ => prompt_password("archive.org password: ").map_err(|e| e.to_string())?,
    };
    if email.is_empty() || password.is_empty() {
        return Err("an email address and a password are needed".into());
    }
    let creds = ia::login(&ia::login_url(), &email, &password).await?;
    ia::save_config(&path, &creds).map_err(|e| format!("cannot save {}: {e}", path.display()))?;
    eprintln!("Saved your archive.org keys to {}", path.display());
    Ok(())
}

async fn upload(mut args: IaArgs, files: Vec<PathBuf>) -> Result<(), String> {
    let template = args
        .item
        .clone()
        .ok_or("--ia-item is required: name the archive.org item to upload into")?;
    for f in &files {
        if !f.is_file() {
            return Err(format!("{} is not a file", f.display()));
        }
    }
    let vars = ia::ItemVars {
        started: chrono::Utc::now(),
        ..Default::default()
    };
    let item =
        ia::item_identifier(Some(&template), &vars).map_err(|e| format!("--ia-item: {e}"))?;
    // grab-site's defaults name the crawl; here there is none.
    args.title.get_or_insert_with(|| item.clone());
    args.description.get_or_insert_with(String::new);
    let meta = ia::item_metadata(&args, &vars)?;
    let creds = ia::resolve_credentials(args.config.as_deref().map(Path::new)).await?;
    let uploader = ia::Uploader::new(creds, ia::upload_options(&args, item, meta))?;
    let mut failed = 0;
    for (i, path) in files.iter().enumerate() {
        let last = i + 1 == files.len();
        if let Err(e) = uploader.upload(path, !args.no_derive && last).await {
            log::error!("{e}");
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!(
            "{failed} of {} file(s) were not uploaded",
            files.len()
        ));
    }
    log::info!("Done: {}", uploader.details_url());
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    grabsite::console::init_logging(grabsite::log_level());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let result = runtime.block_on(async {
        match cli.command {
            Command::Login { email, config } => login(email, config).await,
            Command::Upload { ia, files } => upload(ia, files).await,
        }
    });
    if let Err(e) = result {
        log::error!("{e}");
        std::process::exit(1);
    }
}
