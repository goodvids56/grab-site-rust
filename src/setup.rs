//! grab-site's start-up: validate options, create (or resume) the crawl
//! directory and its control files, then run the crawl.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rand::RngCore;
use regex::Regex;

use crate::cli::{Args, EngineArgs, Explicit};
use crate::crawler::{CrawlConfig, run_crawl};
use crate::util::{check_igset_name, is_http_url, parse_status_codes, split_igsets};

pub const REMOTE_INPUT_TIMEOUT: Duration = Duration::from_secs(60);

/// A failure that ends grab-site with exit code 1 after logging the message.
#[derive(Debug)]
pub struct Fatal(pub String);

impl<E: std::fmt::Display> From<E> for Fatal {
    fn from(e: E) -> Self {
        Fatal(e.to_string())
    }
}

macro_rules! fatal {
    ($($t:tt)*) => { return Err(Fatal(format!($($t)*))) };
}

fn read_text(dir: &Path, name: &str) -> std::io::Result<String> {
    std::fs::read_to_string(dir.join(name))
}

fn write_text(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    std::fs::write(dir.join(name), text)
}

/// Create the empty control file name when present, and remove it otherwise.
fn set_marker(dir: &Path, name: &str, present: bool) -> std::io::Result<()> {
    let path = dir.join(name);
    if present {
        std::fs::write(path, "")
    } else {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

fn write_igsets(dir: &Path, igsets: &str, no_global: bool) -> std::io::Result<()> {
    write_text(
        dir,
        "igsets",
        &format!("{}{igsets}", if no_global { "" } else { "global," }),
    )
}

fn write_ignores(dir: &Path, import_ignores: Option<&str>) -> std::io::Result<()> {
    let text = match import_ignores {
        Some(path) => std::fs::read_to_string(path)?,
        None => String::new(),
    };
    write_text(dir, "ignores", &text)
}

/// The identity of an interrupted crawl, read back from its control files.
#[derive(Debug, PartialEq)]
pub struct ResumeState {
    pub id: String,
    pub start_url: String,
    pub all_start_urls: Vec<String>,
    pub warc_name: String,
}

pub fn load_resume_state(dir: &Path) -> Result<ResumeState, Fatal> {
    if !dir.is_dir() {
        fatal!("--resume: {} is not a directory", dir.display());
    }
    let missing = |name: &str| {
        Fatal(format!(
            "--resume: {} does not look like a crawl directory (missing {name})",
            dir.display()
        ))
    };
    let id = read_text(dir, "id")
        .map_err(|_| missing("id"))?
        .trim()
        .to_string();
    let start_url = read_text(dir, "start_url")
        .map_err(|_| missing("start_url"))?
        .trim()
        .to_string();
    let all_start_urls = read_text(dir, "all_start_urls")
        .map_err(|_| missing("all_start_urls"))?
        .split_whitespace()
        .map(String::from)
        .collect();
    if !dir.join("wpull.db").exists() {
        return Err(missing("wpull.db"));
    }
    let warc_name = match read_text(dir, "warc_name") {
        Ok(name) => name.trim().to_string(),
        Err(_) => {
            // Crawls started before warc_name was recorded: infer it from the CDX file.
            let mut cdx: Vec<String> = std::fs::read_dir(dir)?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".cdx"))
                .collect();
            cdx.sort();
            match cdx.first() {
                Some(name) => name[..name.len() - 4].to_string(),
                None => fatal!(
                    "--resume: cannot determine the WARC name in {}",
                    dir.display()
                ),
            }
        }
    };
    Ok(ResumeState {
        id,
        start_url,
        all_start_urls,
        warc_name,
    })
}

/// Write the control files for options that were given again when resuming.
/// Anything not given keeps the value from the original run, including
/// control files edited by hand while the crawl was stopped.
pub fn apply_resume_overrides(dir: &Path, explicit: &Explicit, args: &Args) -> std::io::Result<()> {
    if explicit.concurrency {
        write_text(
            dir,
            "concurrency",
            &args.effective_concurrency().to_string(),
        )?;
    }
    if explicit.delay {
        write_text(dir, "delay", &args.delay)?;
    }
    if explicit.max_content_length {
        write_text(
            dir,
            "max_content_length",
            &args.max_content_length.to_string(),
        )?;
    }
    if explicit.igsets {
        write_igsets(dir, args.effective_igsets(), args.no_global_igset)?;
    }
    if explicit.video {
        set_marker(dir, "video", args.video())?;
    }
    if explicit.igon {
        set_marker(dir, "igoff", !args.igon())?;
    }
    if explicit.import_ignores {
        write_ignores(dir, args.import_ignores.as_deref())?;
    }
    Ok(())
}

/// Fail unless dir is absent or an empty directory, so a new crawl can use it.
pub fn check_new_dir(dir: &Path) -> Result<(), Fatal> {
    if std::fs::symlink_metadata(dir).is_err() {
        return Ok(());
    }
    if dir.is_dir() && std::fs::read_dir(dir)?.next().is_none() {
        return Ok(());
    }
    fatal!(
        "{} already exists and is not an empty directory; use --resume to continue a crawl there, or choose another --dir",
        dir.display()
    )
}

/// The base name for WARC files (and the default DIR): the start URL without
/// its scheme, the date, and the first 8 characters of the id. Only characters
/// that need no quoting in shells or cmd.exe are kept.
pub fn warc_name(claim_start_url: &str, ymd: &str, id: &str) -> String {
    let no_proto = claim_start_url
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(claim_start_url);
    let no_trailing: String = no_proto.trim_end_matches('/').chars().take(100).collect();
    let unwanted = Regex::new(r"[^-_a-zA-Z0-9.,+]").unwrap();
    let cleaned = unwanted.replace_all(&no_trailing, "-");
    let id8: String = id.chars().take(8).collect();
    format!("{}-{ymd}-{id8}", cleaned.trim_start_matches('-'))
}

pub(crate) fn absolute(path: &str) -> PathBuf {
    let p = Path::new(path);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    // Lexically clean "." and ".." like os.path.abspath.
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// A file:// URL naming an absolute path. On Windows the path's backslashes
/// become slashes: `C:\list.txt` is `file:///C:/list.txt`, and the UNC path
/// `\\host\share\list.txt` is `file://host/share/list.txt`.
pub(crate) fn file_url(path: &Path) -> String {
    let path = path.display().to_string();
    if cfg!(windows) {
        let path = path.replace('\\', "/");
        match path.strip_prefix("//") {
            Some(unc) => format!("file://{unc}"),
            None => format!("file:///{path}"),
        }
    } else {
        format!("file://{path}")
    }
}

async fn download_input_file(url: &str, dest: &Path) -> Result<(), Fatal> {
    log::info!("Downloading input file from {url}");
    let client = crate::http::HttpClient::new(crate::http::HttpOptions {
        read_timeout: REMOTE_INPUT_TIMEOUT,
        connect_timeout: REMOTE_INPUT_TIMEOUT,
        dns_timeout: REMOTE_INPUT_TIMEOUT,
        inet4_only: false,
    });
    let mut current =
        url::Url::parse(url).map_err(|e| Fatal(format!("--input-file {url:?}: {e}")))?;
    for _ in 0..10 {
        let headers = vec![(
            "User-Agent".to_string(),
            format!("grab-site/{}", crate::VERSION),
        )];
        let ex = client
            .send(&current, &headers)
            .await
            .map_err(|e| Fatal(format!("Cannot download {url}: {e}")))?;
        let status = ex.head.status;
        let location = ex.head.header("location").map(String::from);
        let tmp = tempfile::tempfile()?;
        let mut sink = crate::http::BodySink::new(tmp, Some(usize::MAX));
        client
            .read_body(ex, &mut sink)
            .await
            .map_err(|e| Fatal(format!("Cannot download {url}: {e}")))?;
        if (300..400).contains(&status) {
            if let Some(loc) = location {
                current = current
                    .join(&loc)
                    .map_err(|e| Fatal(format!("Bad redirect from {current}: {e}")))?;
                continue;
            }
        }
        if !(200..300).contains(&status) {
            fatal!("Cannot download {url}: HTTP status {status}");
        }
        std::fs::write(dest, sink.kept.unwrap_or_default())?;
        return Ok(());
    }
    fatal!("Cannot download {url}: too many redirects")
}

/// Run grab-site with parsed arguments. Returns the process exit code.
pub async fn main(args: Args, explicit: Explicit) -> i32 {
    crate::console::init_logging(if args.debug {
        log::LevelFilter::Debug
    } else {
        crate::log_level()
    });
    match run(args, explicit).await {
        Ok(code) => code,
        Err(Fatal(msg)) => {
            log::error!("{msg}");
            1
        }
    }
}

/// The files of the crawl named warc_name in dirs that are not in uploaded,
/// in upload order: the WARC segments, the meta WARC, then the CDX.
pub fn crawl_files_to_upload(
    dirs: &[&Path],
    warc_name: &str,
    uploaded: &[String],
    files: crate::cli::IaFiles,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if files.warc {
        out.extend(crate::crawler::unuploaded_segments(
            dirs, warc_name, uploaded,
        ));
    }
    let mut named = |names: &[String]| {
        let found = dirs.iter().flat_map(|d| names.iter().map(|n| d.join(n)));
        for path in found {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if path.is_file() && !uploaded.iter().any(|u| *u == name) {
                out.push(path);
                return;
            }
        }
    };
    if files.meta {
        named(&[
            format!("{warc_name}-meta.warc.gz"),
            format!("{warc_name}-meta.warc"),
        ]);
    }
    if files.cdx {
        named(&[format!("{warc_name}.cdx")]);
    }
    out
}

/// grab-site --upload-only: upload a finished crawl's files to archive.org.
async fn upload_only(args: &Args) -> Result<i32, Fatal> {
    let Some(dir) = &args.dir else {
        fatal!("--upload-only requires --dir; see --help")
    };
    let dir = absolute(dir);
    let state = load_resume_state(&dir)
        .map_err(|Fatal(msg)| Fatal(msg.replacen("--resume", "--upload-only", 1)))?;
    let finished_dir = args.finished_warc_dir.as_deref().map(absolute);
    let dirs: Vec<&Path> = std::iter::once(dir.as_path())
        .chain(finished_dir.as_deref())
        .collect();
    for d in &dirs {
        let unfinished = std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with(&state.warc_name) && name.ends_with(crate::warc::JOURNAL_SUFFIX)
            });
        if unfinished {
            fatal!(
                "{} has an unfinished WARC; let the crawl finish, or finish it with --resume, before uploading",
                d.display()
            );
        }
    }
    let started = std::fs::metadata(dir.join("start_url"))
        .and_then(|m| m.modified())
        .map(chrono::DateTime::<chrono::Utc>::from)
        .unwrap_or_else(|_| chrono::Utc::now());
    let vars = crate::ia::ItemVars {
        url: state.start_url,
        started,
        id: state.id,
        warc_name: state.warc_name.clone(),
    };
    let remembered = read_text(&dir, crate::ia::ITEM_FILE)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| crate::ia::check_identifier(t).is_ok());
    let item = match (&args.ia.item, &remembered) {
        (Some(template), _) => crate::ia::item_identifier(Some(template), &vars)
            .map_err(|e| Fatal(format!("--ia-item: {e}")))?,
        (None, Some(item)) => item.clone(),
        (None, None) => crate::ia::default_identifier(&vars),
    };
    let record = dir.join(crate::ia::UPLOADED_FILE);
    let uploaded = crate::ia::read_uploaded(&record);
    let files = crawl_files_to_upload(&dirs, &state.warc_name, &uploaded, args.ia_files);
    if files.is_empty() {
        log::info!(
            "Nothing to upload: {} has no files that were not uploaded already",
            dir.display()
        );
        return Ok(0);
    }
    let meta = crate::ia::item_metadata(&args.ia, &vars).map_err(Fatal)?;
    let creds = crate::ia::resolve_credentials(args.ia.config.as_deref().map(Path::new))
        .await
        .map_err(|e| Fatal(format!("--upload-only: {e}")))?;
    let options = crate::ia::upload_options(&args.ia, item.clone(), meta);
    let uploader = crate::ia::Uploader::new(creds, options).map_err(Fatal)?;
    let details = uploader.details_url();
    // Later uploads of this crawl (and --resume --upload-to-ia) use the same item.
    if remembered.is_none() {
        write_text(&dir, crate::ia::ITEM_FILE, &format!("{item}\n"))?;
    }
    log::info!("Uploading {} file(s) to {details}", files.len());
    let queue = crate::ia::UploadQueue::start(std::sync::Arc::new(uploader), Some(record), false);
    for path in files {
        let _ = queue.sender().send(path);
    }
    let failed = queue.finish().await;
    if !failed.is_empty() {
        log::error!(
            "{} file(s) were not uploaded; run --upload-only again to retry them",
            failed.len()
        );
        return Ok(1);
    }
    log::info!("Done: {details}");
    Ok(0)
}

async fn run(mut args: Args, explicit: Explicit) -> Result<i32, Fatal> {
    if args.upload_only {
        return upload_only(&args).await;
    }
    // Check GRAB_SITE_PORT and other values before anything is created, so a
    // bad value doesn't leave a half-made DIR behind.
    let ports = crate::parse_ports(&crate::grab_site_port_env()).map_err(Fatal)?;
    let permanent_error_codes =
        parse_status_codes(&args.permanent_error_status_codes).map_err(Fatal)?;
    let engine: EngineArgs = crate::cli::parse_engine_args(&args.wpull_args).map_err(Fatal)?;
    if !args.upload_to_ia && (args.ia.any_given() || args.ia_upload_at_end) {
        fatal!("The --ia-* options take effect only with --upload-to-ia");
    }

    let mut input_file = args.input_file.clone();
    let id: String;
    let warc_name_: String;
    let claim_start_url: String;
    let mut start_urls = args.start_url.clone();

    if args.resume {
        let Some(dir) = &args.dir else {
            fatal!("--resume requires --dir; see --help")
        };
        if input_file.is_some() || !start_urls.is_empty() || args.id.is_some() {
            fatal!("--resume takes START_URL, --input-file and --id from DIR; do not specify them");
        }
        let state = load_resume_state(&absolute(dir))?;
        id = state.id;
        warc_name_ = state.warc_name;
        claim_start_url = state.start_url;
        start_urls = state.all_start_urls;
        if start_urls.is_empty() {
            input_file = Some(
                absolute(dir)
                    .join("input_file")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    } else if input_file.is_none() && start_urls.is_empty() {
        fatal!("Neither START_URL nor --input-file was given; see --help");
    } else if input_file.is_some() && !start_urls.is_empty() {
        fatal!("Specify either START_URL or --input-file, not both; see --help");
    } else {
        id = String::new();
        warc_name_ = String::new();
        claim_start_url = String::new();
    }

    // Check ignore set names before anything is created, so a typo fails fast.
    let igsets = args.effective_igsets().to_string();
    for name in split_igsets(&igsets) {
        check_igset_name(&name).map_err(Fatal)?;
        if crate::assets::ignore_set(&name).is_none() {
            fatal!(
                "Unknown ignore set {name:?}; available: {}",
                crate::assets::ignore_set_names().join(", ")
            );
        }
    }

    let input_is_remote = input_file.as_deref().is_some_and(is_http_url);
    if let Some(f) = input_file.as_deref() {
        if f.starts_with("ftp://") {
            fatal!("--input-file {f:?}: ftp:// is not supported; download the list first");
        }
    }
    if let Some(f) = &args.import_ignores {
        if !Path::new(f).is_file() {
            fatal!("--import-ignores {f:?} is not a file");
        }
    }
    if !args.resume {
        if let Some(f) = input_file.as_deref() {
            if !input_is_remote && !Path::new(f).is_file() {
                fatal!("--input-file {f:?} is not a file");
            }
        }
    }

    // When the crawl started: now, or for a resumed crawl, when DIR was made.
    let started = match &args.dir {
        Some(dir) if args.resume => std::fs::metadata(absolute(dir).join("start_url"))
            .and_then(|m| m.modified())
            .map(chrono::DateTime::<chrono::Utc>::from)
            .unwrap_or_else(|_| chrono::Utc::now()),
        _ => chrono::Utc::now(),
    };
    let (id, warc_name_, claim_start_url) = if args.resume {
        (id, warc_name_, claim_start_url)
    } else {
        for url in &start_urls {
            if !is_http_url(url) {
                fatal!("START_URL must be an http:// or https:// URL, not {url:?}");
            }
        }
        let claim = if let Some(first) = start_urls.first() {
            first.clone()
        } else if input_is_remote {
            input_file.clone().unwrap()
        } else {
            file_url(&absolute(input_file.as_deref().unwrap()))
        };
        let id = args.id.clone().unwrap_or_else(|| {
            let mut bytes = [0u8; 16];
            rand::rng().fill_bytes(&mut bytes);
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        });
        let ymd = started.format("%Y-%m-%d").to_string();
        let name = warc_name(&claim, &ymd, &id);
        (id, name, claim)
    };

    // Find the archive.org keys before anything is created, so a missing key
    // or a failed login doesn't leave a half-made DIR behind.
    let upload = if args.upload_to_ia {
        let vars = crate::ia::ItemVars {
            url: claim_start_url.clone(),
            started,
            id: id.clone(),
            warc_name: warc_name_.clone(),
        };
        // A resumed crawl keeps uploading into the item it started with.
        let remembered = match (&args.dir, &args.ia.item) {
            (Some(dir), None) if args.resume => read_text(&absolute(dir), crate::ia::ITEM_FILE)
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| crate::ia::check_identifier(t).is_ok()),
            _ => None,
        };
        let item = match remembered {
            Some(item) => item,
            None => crate::ia::item_identifier(args.ia.item.as_deref(), &vars)
                .map_err(|e| Fatal(format!("--ia-item: {e}")))?,
        };
        let meta = crate::ia::item_metadata(&args.ia, &vars).map_err(Fatal)?;
        let creds = crate::ia::resolve_credentials(args.ia.config.as_deref().map(Path::new))
            .await
            .map_err(|e| Fatal(format!("--upload-to-ia: {e}")))?;
        let options = crate::ia::upload_options(&args.ia, item, meta);
        let uploader = crate::ia::Uploader::new(creds, options).map_err(Fatal)?;
        log::info!(
            "Finished files will be uploaded to {}",
            uploader.details_url()
        );
        Some(crate::crawler::IaUpload {
            uploader: std::sync::Arc::new(uploader),
            files: args.ia_files,
            at_end: args.ia_upload_at_end,
        })
    } else {
        None
    };

    let working_dir = absolute(args.dir.as_deref().unwrap_or(&warc_name_));
    let temp_dir = working_dir.join("temp");

    if args.resume {
        match crate::warc::recover_journals(&working_dir, &warc_name_) {
            Ok(changed) => {
                for path in changed {
                    log::warn!(
                        "Truncated {} to remove a partial record from the interrupted run",
                        path.display()
                    );
                }
            }
            Err(e) => fatal!(
                "Cannot undo the interrupted WARC write in {}: {e}; remove the *-wpullinc file named there after checking the WARC by hand",
                working_dir.display()
            ),
        }
        apply_resume_overrides(&working_dir, &explicit, &args)?;
        // A fresh temp/ avoids stale files from the interrupted run.
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir)?;
        // DIR/stop was created by the graceful stop that ended the previous run;
        // if it survived, the resumed crawl would stop on its first response.
        let _ = std::fs::remove_file(working_dir.join("stop"));
        log::info!("Resuming crawl in {}", working_dir.display());
    } else {
        check_new_dir(&working_dir)?;
        std::fs::create_dir_all(&temp_dir)?;
        let dir = &working_dir;
        if let Some(f) = &input_file {
            let dest = dir.join("input_file");
            if input_is_remote {
                download_input_file(f, &dest).await?;
            } else {
                std::fs::copy(f, &dest)?;
            }
        }
        write_text(dir, "id", &id)?;
        write_text(dir, "start_url", &claim_start_url)?;
        write_text(
            dir,
            "all_start_urls",
            &start_urls
                .iter()
                .map(|u| format!("{u}\n"))
                .collect::<String>(),
        )?;
        write_text(
            dir,
            "concurrency",
            &args.effective_concurrency().to_string(),
        )?;
        write_text(
            dir,
            "max_content_length",
            &args.max_content_length.to_string(),
        )?;
        write_igsets(dir, &igsets, args.no_global_igset)?;
        if args.video() {
            set_marker(dir, "video", true)?;
        }
        if !args.igon() {
            set_marker(dir, "igoff", true)?;
        }
        write_ignores(dir, args.import_ignores.as_deref())?;
        write_text(dir, "delay", &args.delay)?;
        write_text(dir, "scrape", "")?;
        write_text(dir, "warc_name", &warc_name_)?;
    }

    if let Some(u) = &upload {
        write_text(
            &working_dir,
            crate::ia::ITEM_FILE,
            &format!("{}\n", u.uploader.options.item),
        )?;
    }

    args.start_url = start_urls;
    let ws_host = std::env::var("GRAB_SITE_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let config = CrawlConfig {
        working_dir,
        warc_name: warc_name_,
        recursive: args.recursive(),
        offsite_links: args.offsite_links(),
        sitemaps: args.sitemaps(),
        dupespotter: args.dupespotter(),
        level: args.level,
        page_requisites_level: args.page_requisites_level,
        user_agent: args.ua.clone(),
        warc_max_size: args.warc_max_size,
        finished_warc_dir: args.finished_warc_dir.as_deref().map(absolute),
        permanent_error_codes,
        resume: args.resume,
        engine,
        ws_url: crate::dashboard_client::server_url(&ws_host, &ports),
        command_line: std::env::args().collect::<Vec<_>>().join(" "),
        upload,
    };
    Ok(run_crawl(config).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warc_names_are_shell_safe() {
        assert_eq!(
            warc_name("http://example.com/", "2026-01-02", "0123456789abcdef"),
            "example.com-2026-01-02-01234567"
        );
        assert_eq!(
            warc_name("https://e.com/a b/$(rm)?x=1&y", "2026-01-02", "abc"),
            "e.com-a-b---rm--x-1-y-2026-01-02-abc"
        );
        assert_eq!(warc_name("file:///tmp/list", "d", "i"), "tmp-list-d-i");
        assert_eq!(
            warc_name("http://x.com/a,b+c_d-e.f", "d", "i"),
            "x.com-a,b+c_d-e.f-d-i"
        );
    }

    #[test]
    fn resume_state_roundtrip_and_cdx_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert!(load_resume_state(d).is_err(), "missing files");
        write_text(d, "id", "abc\n").unwrap();
        write_text(d, "start_url", "http://e.com/").unwrap();
        write_text(d, "all_start_urls", "http://e.com/\nhttp://f.com/\n").unwrap();
        assert!(load_resume_state(d).is_err(), "missing wpull.db");
        write_text(d, "wpull.db", "").unwrap();
        assert!(load_resume_state(d).is_err(), "no warc name");
        write_text(d, "old-name.cdx", "").unwrap();
        let s = load_resume_state(d).unwrap();
        assert_eq!(s.warc_name, "old-name");
        assert_eq!(s.id, "abc");
        assert_eq!(s.all_start_urls, vec!["http://e.com/", "http://f.com/"]);
        write_text(d, "warc_name", "new-name").unwrap();
        assert_eq!(load_resume_state(d).unwrap().warc_name, "new-name");
    }

    #[test]
    fn new_dir_checks() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_new_dir(&dir.path().join("absent")).is_ok());
        assert!(check_new_dir(dir.path()).is_ok(), "empty dir is fine");
        write_text(dir.path(), "x", "").unwrap();
        assert!(check_new_dir(dir.path()).is_err());
    }

    #[test]
    fn resume_overrides_only_touch_explicit_options() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        write_text(d, "concurrency", "7").unwrap();
        write_text(d, "delay", "100").unwrap();
        set_marker(d, "video", true).unwrap();
        set_marker(d, "igoff", true).unwrap();
        let (args, explicit) =
            crate::cli::parse_from(["grab-site", "--concurrency", "4", "--no-video", "--igon"])
                .unwrap();
        apply_resume_overrides(d, &explicit, &args).unwrap();
        assert_eq!(read_text(d, "concurrency").unwrap(), "4");
        assert_eq!(read_text(d, "delay").unwrap(), "100");
        assert!(!d.join("video").exists());
        assert!(!d.join("igoff").exists());
        let (args, explicit) = crate::cli::parse_from(["grab-site", "--igsets", "forums"]).unwrap();
        apply_resume_overrides(d, &explicit, &args).unwrap();
        assert_eq!(read_text(d, "igsets").unwrap(), "global,forums");
    }

    #[test]
    fn crawl_files_to_upload_skips_uploaded_files_and_keeps_order() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for name in [
            "c-00000.warc.gz",
            "c-00001.warc.gz",
            "c.cdx",
            "other-00000.warc.gz",
        ] {
            write_text(a.path(), name, "").unwrap();
        }
        for name in ["c-00002.warc.gz", "c-meta.warc.gz"] {
            write_text(b.path(), name, "").unwrap();
        }
        let all = crate::cli::IaFiles {
            warc: true,
            meta: true,
            cdx: true,
        };
        let dirs = [a.path(), b.path()];
        let names = |files: Vec<PathBuf>| -> Vec<String> {
            files
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        let uploaded = vec!["c-00000.warc.gz".to_string()];
        assert_eq!(
            names(crawl_files_to_upload(&dirs, "c", &uploaded, all)),
            [
                "c-00001.warc.gz",
                "c-00002.warc.gz",
                "c-meta.warc.gz",
                "c.cdx"
            ]
        );
        let only_cdx = crate::cli::IaFiles {
            warc: false,
            meta: false,
            ..all
        };
        assert_eq!(
            names(crawl_files_to_upload(&dirs, "c", &[], only_cdx)),
            ["c.cdx"]
        );
        let uploaded = vec!["c.cdx".to_string()];
        assert!(crawl_files_to_upload(&dirs, "c", &uploaded, only_cdx).is_empty());
    }

    #[test]
    fn absolute_paths() {
        assert!(absolute("rel/../x").ends_with("x"));
        assert!(absolute("rel/../x").is_absolute());
        #[cfg(unix)]
        assert_eq!(absolute("/a/./b/../c"), PathBuf::from("/a/c"));
        #[cfg(windows)]
        {
            assert_eq!(absolute(r"C:\a\.\b\..\c"), PathBuf::from(r"C:\a\c"));
            assert_eq!(absolute("C:/a/b/../c"), PathBuf::from(r"C:\a\c"));
        }
    }

    #[test]
    fn file_urls() {
        #[cfg(unix)]
        assert_eq!(file_url(Path::new("/tmp/list")), "file:///tmp/list");
        #[cfg(windows)]
        {
            assert_eq!(
                file_url(Path::new(r"C:\Users\me\list.txt")),
                "file:///C:/Users/me/list.txt"
            );
            assert_eq!(
                file_url(Path::new(r"\\host\share\list.txt")),
                "file://host/share/list.txt"
            );
        }
    }
}
