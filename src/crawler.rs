//! The crawl engine.
//!
//! A coordinator takes URLs from the on-disk queue and runs up to
//! `concurrency` fetches at once. Each fetch follows redirects, writes every
//! request and response to the WARC, extracts links from documents, and
//! queues the links that are in scope and not ignored.
//!
//! grab-site's run-time controls are applied as the crawl goes: the control
//! files in DIR (ignores, igsets, delay, concurrency, max_content_length,
//! video, igoff, scrape, stop) are re-read within a few seconds of a change.

use std::collections::{BTreeSet, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Duration;

use regex::Regex;
use serde_json::json;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use url::Url;

use crate::cli::EngineArgs;
use crate::console::{self, Dashboard, JobData, print_to_terminal};
use crate::control::{FileChangedWatcher, StatCache};
use crate::cookies::CookieJar;
use crate::db::{LinkType, NewUrl, QueuedUrl, Status, UrlTable};
use crate::dupes::{Dupes, DupesOnDisk};
use crate::http::{BodySink, ErrorKind, FetchError, HttpClient, HttpOptions, ResponseHead};
use crate::ignores::{
    CombinedRegexp, expand_pattern, fetch_igset, include_ignore_line, patterns_for_ignore_set,
    save_igset, saved_igset,
};
use crate::links::{DocKind, Link, doc_kind, extract};
use crate::urls::{
    UrlOptions, directory_of, has_video_ext, host_of, normalize, raw_netloc, resolve,
};
use crate::util::{Limit, is_http_url, parse_delay, split_igsets, unix_time_f64};
use crate::warc::{WarcConfig, WarcWriter};

/// Bodies up to this size are kept in memory for link extraction.
const KEEP_LIMIT: usize = 32 * 1024 * 1024;
/// Bodies below this size are checked for duplicates.
const DUPE_LIMIT: u64 = 30 * 1024 * 1024;
/// Decompressed bodies (Content-Encoding) are cut off at this size.
const DECODED_LIMIT: u64 = 64 * 1024 * 1024;
/// The longest one URL may take, redirects included.
const SESSION_TIMEOUT: Duration = Duration::from_secs(86400 * 2);

#[derive(Clone, Debug)]
pub struct CrawlConfig {
    pub working_dir: PathBuf,
    pub warc_name: String,
    pub recursive: bool,
    pub offsite_links: bool,
    pub sitemaps: bool,
    pub dupespotter: bool,
    pub level: Limit,
    pub page_requisites_level: Limit,
    pub user_agent: String,
    pub warc_max_size: u64,
    pub finished_warc_dir: Option<PathBuf>,
    pub permanent_error_codes: Vec<u16>,
    pub resume: bool,
    pub engine: EngineArgs,
    pub ws_url: String,
    pub command_line: String,
    /// Upload finished files to archive.org.
    pub upload: Option<IaUpload>,
}

/// How to upload a crawl's files to archive.org.
#[derive(Clone, Debug)]
pub struct IaUpload {
    pub uploader: Arc<crate::ia::Uploader>,
    pub files: crate::cli::IaFiles,
    /// Upload nothing until the crawl is over.
    pub at_end: bool,
}

/// WARC segments of warc_name, in dirs, that are not listed in uploaded:
/// finished by an interrupted run but not uploaded yet.
pub(crate) fn unuploaded_segments(
    dirs: &[&Path],
    warc_name: &str,
    uploaded: &[String],
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name
                .strip_prefix(warc_name)
                .and_then(|r| r.strip_prefix('-'))
            else {
                continue;
            };
            let seq = rest
                .strip_suffix(".warc.gz")
                .or_else(|| rest.strip_suffix(".warc"));
            let is_segment =
                seq.is_some_and(|n| n.len() == 5 && n.bytes().all(|b| b.is_ascii_digit()));
            if is_segment && !uploaded.contains(&name) {
                found.push(entry.path());
            }
        }
    }
    found.sort_by_key(|p| p.file_name().map(|n| n.to_os_string()));
    found
}

/// Which URLs the crawl may recurse into.
#[derive(Default)]
struct Scope {
    /// Normalized start URLs; never ignored.
    start_urls: HashSet<String>,
    /// Lowercase hostnames of the start URLs.
    hosts: HashSet<String>,
    /// (host, directory) pairs: links on a start host must be under one of these.
    dirs: Vec<(String, String)>,
    /// Netlocs as written in the start URLs, for {any_start_netloc}.
    netlocs: BTreeSet<String>,
}

impl Scope {
    fn add_root(&mut self, url: &Url) {
        let host = host_of(url);
        let dir = directory_of(url);
        if !self.dirs.contains(&(host.clone(), dir.clone())) {
            self.dirs.push((host.clone(), dir));
        }
        self.hosts.insert(host);
    }

    fn under_start_dir(&self, host: &str, path: &str) -> bool {
        self.dirs
            .iter()
            .any(|(h, d)| h == host && path.starts_with(d.as_str()))
    }
}

struct Policy {
    igsets: FileChangedWatcher,
    ignores_file: FileChangedWatcher,
    delay: FileChangedWatcher,
    concurrency: FileChangedWatcher,
    max_content_length: FileChangedWatcher,
    ignores: Arc<CombinedRegexp>,
    scrapers_removed: bool,
    scrape_restore_warned: bool,
}

#[derive(Default)]
struct ErrorCounts {
    server: AtomicU64,
    protocol: AtomicU64,
    ssl: AtomicU64,
    network: AtomicU64,
    io: AtomicU64,
}

impl ErrorCounts {
    fn count(&self, kind: ErrorKind) {
        let c = match kind {
            ErrorKind::Network => &self.network,
            ErrorKind::Ssl => &self.ssl,
            ErrorKind::Protocol => &self.protocol,
            ErrorKind::Io => &self.io,
        };
        c.fetch_add(1, Ordering::Relaxed);
    }

    /// The exit code, as wpull computed it: the most important kind of error seen.
    fn exit_code(&self) -> i32 {
        let seen = |c: &AtomicU64| c.load(Ordering::Relaxed) > 0;
        if seen(&self.server) {
            8
        } else if seen(&self.protocol) {
            7
        } else if seen(&self.ssl) {
            5
        } else if seen(&self.network) {
            4
        } else if seen(&self.io) {
            3
        } else {
            0
        }
    }
}

struct Crawl {
    cfg: CrawlConfig,
    url_opts: UrlOptions,
    db: Mutex<UrlTable>,
    warc: Arc<Mutex<WarcWriter>>,
    http: HttpClient,
    cookies: CookieJar,
    dupes: Option<Box<dyn Dupes>>,
    stats: StatCache,
    policy: Mutex<Policy>,
    job: Arc<Mutex<JobData>>,
    dashboard: &'static Dashboard,
    scope: RwLock<Scope>,
    skipped_videos: Mutex<File>,
    skipped_max_content_length: Mutex<File>,
    /// URLs of ignore sets being downloaded.
    igset_downloads: Arc<Mutex<HashSet<String>>>,
    /// Set when one of them has arrived and the ignores need a rebuild.
    igset_downloaded: Arc<AtomicBool>,
    stopping: AtomicBool,
    errors: ErrorCounts,
    temp_dir: PathBuf,
}

/// How handle_pre_response decided.
enum PreResponse {
    Normal,
    /// Don't download the body; the item is done.
    Finish,
}

/// The end of one URL's fetch, after any redirects.
struct Fetched {
    url: Url,
    head: ResponseHead,
    body: Option<Vec<u8>>,
    payload_len: u64,
    finished_early: bool,
}

static ICY_FIELD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?i)^(icy-|ice-|x-audiocast-)").unwrap());
static ICY_VALUE: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)^icecast").unwrap());

/// The ignore tag if the response looks like an Icecast/SHOUTcast stream.
pub fn find_icy_reason(head: &ResponseHead) -> Option<&'static str> {
    if head.version == "ICY" {
        return Some("[icy version]");
    }
    for (field, value) in &head.headers {
        if ICY_FIELD.is_match(field) {
            return Some("[icy field]");
        }
        if field.eq_ignore_ascii_case("server") && ICY_VALUE.is_match(value) {
            return Some("[icy server]");
        }
    }
    None
}

pub fn has_content_type_video(head: &ResponseHead) -> bool {
    head.header("content-type")
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("video/"))
}

fn cf(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

/// The non-blank lines of text, stripped.
fn split_url_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// The crawl's start URLs: from all_start_urls, or for an --input-file crawl,
/// from the copy of the input file in DIR.
fn read_start_urls(dir: &Path) -> Vec<String> {
    let urls =
        split_url_lines(&std::fs::read_to_string(cf(dir, "all_start_urls")).unwrap_or_default());
    if urls.is_empty() {
        if let Ok(text) = std::fs::read_to_string(cf(dir, "input_file")) {
            return split_url_lines(&text);
        }
    }
    urls
}

/// Whether to keep a body in memory for link extraction, from its Content-Type and path.
fn worth_keeping(head: &ResponseHead, url: &Url) -> bool {
    let ct = head
        .header("content-type")
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = ct.split(';').next().unwrap_or("").trim();
    let path = url.path().to_ascii_lowercase();
    mime.is_empty()
        || mime.contains("html")
        || mime.contains("css")
        || mime.contains("xml")
        || mime == "text/plain"
        || mime == "application/octet-stream"
        || path.ends_with(".css")
        || path.ends_with(".xml")
}

/// Undo Content-Encoding (servers sometimes compress despite Accept-Encoding: identity).
fn decode_content(head: &ResponseHead, body: &[u8]) -> Vec<u8> {
    let enc = head
        .header("content-encoding")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mut out = Vec::new();
    let ok = match enc.as_str() {
        "gzip" | "x-gzip" => flate2::read::MultiGzDecoder::new(body)
            .take(DECODED_LIMIT)
            .read_to_end(&mut out)
            .is_ok(),
        "deflate" => {
            flate2::read::ZlibDecoder::new(body)
                .take(DECODED_LIMIT)
                .read_to_end(&mut out)
                .is_ok()
                || {
                    out.clear();
                    flate2::read::DeflateDecoder::new(body)
                        .take(DECODED_LIMIT)
                        .read_to_end(&mut out)
                        .is_ok()
                }
        }
        _ => false,
    };
    if ok { out } else { body.to_vec() }
}

impl Crawl {
    fn dir(&self) -> &Path {
        &self.cfg.working_dir
    }

    fn job<R>(&self, f: impl FnOnce(&mut JobData) -> R) -> R {
        // Never log while holding this lock: logging reads job_data too.
        f(&mut self.job.lock().unwrap())
    }

    fn is_start_url(&self, url: &str) -> bool {
        self.scope.read().unwrap().start_urls.contains(url)
    }

    // ---- control files ----

    fn update_ignores(&self) {
        let mut p = self.policy.lock().unwrap();
        // Check both (no short-circuit) so each records its pending mtime.
        let igsets_changed = p.igsets.has_changed(&self.stats);
        let ignores_changed = p.ignores_file.has_changed(&self.stats);
        let downloaded = self.igset_downloaded.swap(false, Ordering::SeqCst);
        if !(igsets_changed || ignores_changed || downloaded) {
            return;
        }
        match self.rebuild_ignores() {
            Ok(c) => p.ignores = Arc::new(c),
            // Keep the previous set. The files are still marked seen, so the
            // error is logged once per change rather than once per URL.
            Err(e) => log::error!("Could not load ignores; keeping the previous set: {e}"),
        }
        p.igsets.mark_seen();
        p.ignores_file.mark_seen();
    }

    fn rebuild_ignores(&self) -> Result<CombinedRegexp, String> {
        let netlocs = self.scope.read().unwrap().netlocs.clone();
        let mut ignores = BTreeSet::new();
        let igset_names = match std::fs::read_to_string(cf(self.dir(), "igsets")) {
            Ok(t) => split_igsets(&t),
            Err(e) => {
                // Still apply the user's own ignores file below.
                log::error!("Could not read igsets, using no ignore sets: {e}");
                Vec::new()
            }
        };
        for name in igset_names {
            let patterns = if is_http_url(&name) {
                match std::fs::read_to_string(saved_igset(self.dir(), &name)) {
                    Ok(t) => Ok(crate::ignores::pattern_lines(&t)
                        .map(String::from)
                        .collect()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        self.download_igset(name);
                        continue;
                    }
                    Err(e) => Err(e.to_string()),
                }
            } else {
                patterns_for_ignore_set(&name)
            };
            match patterns {
                Ok(patterns) => {
                    for p in patterns.iter().filter(|p| include_ignore_line(p)) {
                        ignores.extend(expand_pattern(p, &netlocs));
                    }
                }
                // Skip just this set; the others still apply.
                Err(e) => log::error!("Skipping ignore set {name:?}: {e}"),
            }
        }
        let text = std::fs::read_to_string(cf(self.dir(), "ignores"))
            .map_err(|e| format!("cannot read ignores: {e}"))?;
        for p in crate::ignores::pattern_lines(&text).filter(|p| include_ignore_line(p)) {
            ignores.extend(expand_pattern(p, &netlocs));
        }
        let patterns: Vec<String> = ignores.into_iter().collect();
        let combined = CombinedRegexp::new(&patterns);
        for (pattern, error) in &combined.rejected {
            log::error!("Skipping invalid ignore pattern {pattern:?}: {error}");
        }
        print_to_terminal(&format!("Using these {} ignores:", combined.accepted.len()));
        let mut accepted = combined.accepted.clone();
        accepted.sort();
        for ig in accepted {
            print_to_terminal(&format!("\t{ig}"));
        }
        Ok(combined)
    }

    /// Download an ignore set whose URL was added to DIR/igsets during the
    /// crawl, without holding the crawl up. It applies from the first URL
    /// after the download.
    fn download_igset(&self, url: String) {
        if !self.igset_downloads.lock().unwrap().insert(url.clone()) {
            return; // Already on its way.
        }
        let dir = self.dir().to_path_buf();
        let downloads = self.igset_downloads.clone();
        let downloaded = self.igset_downloaded.clone();
        tokio::spawn(async move {
            let result = match fetch_igset(&url).await {
                Ok(text) => save_igset(&dir, &url, &text)
                    .map_err(|e| format!("cannot save the ignore set from {url}: {e}")),
                Err(e) => Err(e),
            };
            downloads.lock().unwrap().remove(&url);
            match result {
                Ok(()) => downloaded.store(true, Ordering::SeqCst),
                Err(e) => log::error!("Skipping an ignore set: {e}"),
            }
        });
    }

    fn update_igoff(&self) {
        let igoff = self.stats.exists(&cf(self.dir(), "igoff"));
        self.job(|j| j.suppress_ignore_reports = igoff);
    }

    fn update_video(&self) {
        let video = self.stats.exists(&cf(self.dir(), "video"));
        self.job(|j| j.video = video);
    }

    fn update_scrape(&self) {
        let mut scrape = self.stats.exists(&cf(self.dir(), "scrape"));
        let mut p = self.policy.lock().unwrap();
        if scrape && p.scrapers_removed {
            // Once off, scraping stays off.
            if !p.scrape_restore_warned {
                p.scrape_restore_warned = true;
                log::warn!(
                    "Scraping cannot be turned back on once it is off; start a new crawl to scrape for new URLs"
                );
            }
            scrape = false;
        }
        let was = self.job(|j| std::mem::replace(&mut j.scrape, scrape));
        if was != scrape {
            log::info!(
                "Scraping for new URLs is {}",
                if scrape { "on" } else { "off" }
            );
        }
        if !scrape {
            p.scrapers_removed = true;
        }
    }

    fn update_max_content_length(&self) {
        let value = self
            .policy
            .lock()
            .unwrap()
            .max_content_length
            .apply_if_changed(&self.stats, |t| {
                let limit: i64 = t
                    .trim()
                    .parse()
                    .map_err(|e| format!("invalid number {:?}: {e}", t.trim()))?;
                if limit < -1 {
                    return Err(format!("max_content_length must be >= -1, got {limit}"));
                }
                Ok(limit)
            });
        if let Some(limit) = value {
            self.job(|j| j.max_content_length = limit);
            log::info!("Max content length set to {limit}");
        }
    }

    fn update_delay(&self) {
        let value = self
            .policy
            .lock()
            .unwrap()
            .delay
            .apply_if_changed(&self.stats, parse_delay);
        if let Some((lo, hi)) = value {
            self.job(|j| {
                j.delay_min = lo;
                j.delay_max = hi;
            });
            log::info!("Delay set to {lo}-{hi} ms");
        }
    }

    fn update_concurrency(&self) {
        let value = self
            .policy
            .lock()
            .unwrap()
            .concurrency
            .apply_if_changed(&self.stats, |t| {
                t.trim()
                    .parse::<i64>()
                    .map_err(|e| format!("invalid number {:?}: {e}", t.trim()))
            });
        if let Some(mut c) = value {
            if c < 1 {
                log::warn!("Concurrency {c} is below 1; using 1 instead");
                c = 1;
            }
            self.job(|j| j.concurrency = c as u64);
            log::info!("Concurrency set to {c}");
        }
    }

    /// The delay after a fetch, from DIR/delay; also picks up concurrency changes.
    fn wait_time(&self) -> Duration {
        self.update_delay();
        self.update_concurrency();
        let (lo, hi) = self.job(|j| (j.delay_min, j.delay_max));
        let ms = if hi > lo {
            rand::random_range(lo..=hi)
        } else {
            lo
        };
        Duration::from_millis(ms)
    }

    fn should_stop(&self) -> bool {
        self.stats.exists(&cf(self.dir(), "stop"))
    }

    // ---- ignores ----

    /// The ignore pattern matching url, if any.
    fn ignore_pattern(&self, url: &str) -> Option<String> {
        let ignores = self.policy.lock().unwrap().ignores.clone();
        if !ignores.is_match(url) {
            return None;
        }
        // Finding the specific pattern is slower, so only do it when reporting.
        let suppress = self.job(|j| j.suppress_ignore_reports);
        if suppress {
            Some(String::new())
        } else {
            Some(ignores.first_match(url).unwrap_or("").to_string())
        }
    }

    fn maybe_log_ignore(&self, url: &str, pattern: &str) {
        if self.job(|j| j.suppress_ignore_reports) {
            return;
        }
        print_to_terminal(&format!("IGNOR {url}\n   by {pattern}"));
        self.dashboard
            .put("ignore", json!({"url": url, "pattern": pattern}));
    }

    /// The accept_url check: false if url must not be fetched.
    fn accept_url(&self, url: &str) -> bool {
        if url.starts_with("data:") {
            return false;
        }
        // Ignores never apply to the start URLs.
        if self.is_start_url(url) {
            return true;
        }
        match self.ignore_pattern(url) {
            Some(pattern) => {
                self.maybe_log_ignore(url, &pattern);
                false
            }
            None => true,
        }
    }

    // ---- per-response hooks ----

    fn pre_response(&self, url: &str, head: &ResponseHead) -> PreResponse {
        self.update_scrape();
        self.update_max_content_length();
        let limit = self.job(|j| j.max_content_length);
        if limit != -1 {
            let length = head.content_length();
            if length > limit {
                let _ = writeln!(self.skipped_max_content_length.lock().unwrap(), "{url}");
                self.maybe_log_ignore(
                    url,
                    &format!("[content-length {length} over limit {limit}]"),
                );
                return PreResponse::Finish;
            }
        }
        self.update_video();
        if !self.job(|j| j.video) && (has_content_type_video(head) || has_video_ext(url)) {
            let _ = writeln!(self.skipped_videos.lock().unwrap(), "{url}");
            self.maybe_log_ignore(url, "[video]");
            return PreResponse::Finish;
        }
        if let Some(reason) = find_icy_reason(head) {
            self.maybe_log_ignore(url, reason);
            return PreResponse::Finish;
        }
        print_to_terminal(&format!("{url} ..."));
        PreResponse::Normal
    }

    fn handle_result(&self, url: &str, head: Option<&ResponseHead>, error: Option<&FetchError>) {
        self.update_igoff();
        let (code, message) = match (error, head) {
            (Some(e), _) => (0, e.to_string()),
            (None, Some(h)) => (h.status, h.reason.clone()),
            (None, None) => (0, String::new()),
        };
        let bucket = code / 100;
        self.job(|j| match (code.to_string().len(), bucket) {
            (3, 1) => j.r1xx += 1,
            (3, 2) => j.r2xx += 1,
            (3, 3) => j.r3xx += 1,
            (3, 4) => j.r4xx += 1,
            (3, 5) => j.r5xx += 1,
            _ => j.runk += 1,
        });
        console::log_file_line(&format!("{code} {url} {message}"));
        self.dashboard.put(
            "download",
            json!({"url": url, "response_code": code, "response_message": message}),
        );
        if self.should_stop() && !self.stopping.swap(true, Ordering::SeqCst) {
            log::info!("Stop file found; stopping");
        }
    }

    // ---- fetching ----

    fn request_headers(&self, url: &Url, referer: Option<&str>) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = vec![
            ("User-Agent".into(), self.cfg.user_agent.clone()),
            (
                "Accept".into(),
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".into(),
            ),
            ("Accept-Language".into(), "en-US,en;q=0.5".into()),
            // Uncompressed responses avoid double compression in .warc.gz files.
            ("Accept-Encoding".into(), "identity".into()),
        ];
        if let Some(r) = referer {
            headers.push(("Referer".into(), r.to_string()));
        }
        if let Some(c) = self.cookies.header_for(url) {
            headers.push(("Cookie".into(), c));
        }
        for (k, v) in &self.cfg.engine.headers {
            headers.retain(|(hk, _)| !hk.eq_ignore_ascii_case(k));
            headers.push((k.clone(), v.clone()));
        }
        headers
    }

    async fn write_warc(
        &self,
        url: &Url,
        request: Vec<u8>,
        head: &ResponseHead,
        ip: std::net::IpAddr,
        sink: BodySink,
    ) -> Result<(), FetchError> {
        let warc = self.warc.clone();
        let url_s = url.to_string();
        let status = head.status;
        let mime = head
            .header("content-type")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let redirect = head
            .header("location")
            .and_then(|l| url.join(l).ok())
            .map(|u| u.to_string());
        let block_digest = sink.block_digest();
        let payload_digest = sink.payload_digest();
        let response_len = sink.raw_len;
        let mut file = sink.raw;
        let date = chrono::Utc::now();
        let result = tokio::task::spawn_blocking(move || {
            let mut w = warc.lock().unwrap();
            w.write_exchange(crate::warc::Exchange {
                url: &url_s,
                ip: Some(ip),
                date,
                request: &request,
                response: &mut file,
                response_len,
                block_digest,
                payload_digest,
                status,
                mime: &mime,
                redirect: redirect.as_deref(),
            })
        })
        .await;
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(FetchError {
                kind: ErrorKind::Io,
                message: format!("Cannot write WARC: {e}"),
            }),
            Err(e) => Err(FetchError {
                kind: ErrorKind::Io,
                message: format!("WARC writer failed: {e}"),
            }),
        }
    }

    /// Fetch item, following redirects. Returns the final response.
    async fn fetch(
        &self,
        item: &QueuedUrl,
        claimed: &mut Vec<String>,
    ) -> Result<Fetched, FetchError> {
        let mut url = Url::parse(&item.url).map_err(|e| FetchError {
            kind: ErrorKind::Protocol,
            message: format!("bad URL: {e}"),
        })?;
        let mut referer = item.parent_url.clone();
        let mut hops = 0u32;
        loop {
            let headers = self.request_headers(&url, referer.as_deref());
            let ex = self.http.send(&url, &headers).await?;
            for v in ex.head.header_all("set-cookie") {
                self.cookies.set_from_header(&url, v);
            }
            let head = ex.head.clone();
            if let PreResponse::Finish = self.pre_response(url.as_str(), &head) {
                // The connection is dropped without reading the body.
                return Ok(Fetched {
                    url,
                    head,
                    body: None,
                    payload_len: 0,
                    finished_early: true,
                });
            }
            let keep = worth_keeping(&head, &url).then_some(KEEP_LIMIT);
            let tmp = tempfile::tempfile_in(&self.temp_dir).map_err(|e| FetchError {
                kind: ErrorKind::Io,
                message: format!("cannot create temporary file: {e}"),
            })?;
            let mut sink = BodySink::new(tmp, keep);
            let request = ex.request.clone();
            let ip = ex.ip;
            self.http.read_body(ex, &mut sink).await?;
            let payload_len = sink.payload_len;
            let body = sink.kept.take();
            self.write_warc(&url, request, &head, ip, sink).await?;
            self.job(|j| j.bytes_downloaded += payload_len);
            self.handle_result(url.as_str(), Some(&head), None);

            if (300..400).contains(&head.status) && hops < self.cfg.engine.max_redirect {
                if let Some(target) = head
                    .header("location")
                    .and_then(|l| resolve(&url, l, &self.url_opts))
                {
                    if self.claim_redirect(item, &url, &target) {
                        claimed.push(target.to_string());
                        if item.level == 0 && item.inline_level.is_none() {
                            self.add_start_redirect(&target);
                        }
                        hops += 1;
                        referer = Some(url.to_string());
                        url = target;
                        continue;
                    }
                }
            }
            return Ok(Fetched {
                url,
                head,
                body,
                payload_len,
                finished_early: false,
            });
        }
    }

    /// Decide whether to follow a redirect to target, and if so mark it as taken
    /// so it is not fetched again on its own.
    fn claim_redirect(&self, item: &QueuedUrl, from: &Url, target: &Url) -> bool {
        let t = target.to_string();
        if t == from.as_str() || !self.accept_url(&t) {
            return false;
        }
        let new = NewUrl {
            url: t,
            parent_url: Some(item.url.clone()),
            root_url: Some(item.root_url.clone().unwrap_or_else(|| item.url.clone())),
            level: item.level,
            inline_level: item.inline_level,
            link_type: item.link_type,
        };
        let added = self
            .db
            .lock()
            .unwrap()
            .mark_fetched(&new, Status::InProgress, None);
        match added {
            Ok(true) => {
                self.job(|j| j.items_queued += 1);
                true
            }
            Ok(false) => false,
            Err(e) => {
                log::error!("Cannot record redirect target: {e}");
                false
            }
        }
    }

    /// A start URL redirected: treat the target as a start URL for scope, so a
    /// site that moved (http to https, or to www.) is still crawled recursively.
    fn add_start_redirect(&self, target: &Url) {
        let mut scope = self.scope.write().unwrap();
        let before = scope.dirs.len();
        scope.add_root(target);
        if scope.dirs.len() != before {
            drop(scope);
            let path = cf(self.dir(), "start_url_redirects");
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{target}");
            }
        }
    }

    fn child(&self, item: &QueuedUrl, parent: &Url, base: &Url, link: &Link) -> Option<NewUrl> {
        if link
            .href
            .trim_start()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
        {
            return None;
        }
        let url = resolve(base, &link.href, &self.url_opts)?;
        let (level, inline_level) = {
            let scope = self.scope.read().unwrap();
            if link.inline {
                let il = item.inline_level.unwrap_or(0) + 1;
                if !self.cfg.page_requisites_level.allows(il) {
                    return None;
                }
                (item.level + 1, Some(il))
            } else {
                if !self.cfg.recursive {
                    return None;
                }
                let level = item.level + 1;
                if !self.cfg.level.allows(level) {
                    return None;
                }
                let host = host_of(&url);
                if scope.hosts.contains(&host) {
                    // --no-parent: stay under the start URL's directory.
                    if !scope.under_start_dir(&host, url.path()) {
                        return None;
                    }
                } else {
                    // Other hosts: only pages linked directly from a start host page.
                    let from_start_host =
                        scope.hosts.contains(&host_of(parent)) && item.inline_level.is_none();
                    if !(self.cfg.offsite_links && from_start_host) {
                        return None;
                    }
                }
                (level, None)
            }
        };
        let s = url.to_string();
        if !self.accept_url(&s) {
            return None;
        }
        Some(NewUrl {
            url: s,
            parent_url: Some(item.url.clone()),
            root_url: Some(item.root_url.clone().unwrap_or_else(|| item.url.clone())),
            level,
            inline_level,
            link_type: Some(link.link_type),
        })
    }

    fn queue(&self, urls: &[NewUrl]) {
        if urls.is_empty() {
            return;
        }
        let added = self.db.lock().unwrap().add_many(urls);
        match added {
            Ok(added) => {
                let n = added.len() as u64;
                self.job(|j| j.items_queued += n);
            }
            Err(e) => log::error!("Cannot queue URLs: {e}"),
        }
    }

    /// Extract and queue the links of a fetched document.
    fn scrape(&self, item: &QueuedUrl, fetched: &Fetched) {
        let mut children = Vec::new();
        let item_url = Url::parse(&item.url).unwrap_or_else(|_| fetched.url.clone());
        for (u, inline, lt) in crate::urls::extra_urls(&item.url) {
            let link = Link {
                href: u,
                inline,
                link_type: lt,
            };
            children.extend(self.child(item, &item_url, &item_url, &link));
        }
        if self.job(|j| j.scrape) {
            if let Some(raw) = &fetched.body {
                let ct = fetched.head.header("content-type");
                let body = decode_content(&fetched.head, raw);
                if let Some(kind) = doc_kind(ct, fetched.url.path(), item.link_type, &body) {
                    if !self.is_dupe(kind, &fetched.url, &body, fetched.payload_len) {
                        let ex = extract(kind, &body);
                        let base = ex
                            .base
                            .as_deref()
                            .and_then(|b| fetched.url.join(b).ok())
                            .unwrap_or_else(|| fetched.url.clone());
                        for link in &ex.links {
                            children.extend(self.child(item, &fetched.url, &base, link));
                        }
                    }
                }
            }
        }
        self.queue(&children);
    }

    /// True if the page duplicates an earlier one, so its links should not be
    /// followed (avoiding loops that descend a directory endlessly).
    fn is_dupe(&self, kind: DocKind, url: &Url, body: &[u8], size: u64) -> bool {
        let Some(dupes) = &self.dupes else {
            return false;
        };
        if size >= DUPE_LIMIT {
            return false;
        }
        let digest = if kind == DocKind::Html {
            crate::dupespotter::md5_digest(&crate::dupespotter::process_body(body, url.as_str()))
        } else {
            crate::dupespotter::md5_digest(body)
        };
        match dupes.get_old_url(&digest) {
            Ok(Some(old)) => {
                log::info!("DUPE {url}\n  OF {old}");
                true
            }
            Ok(None) => {
                if let Err(e) = dupes.set_old_url(&digest, url.as_str()) {
                    log::error!("Cannot write dupes_db: {e}");
                }
                false
            }
            Err(e) => {
                log::error!("Cannot read dupes_db: {e}");
                false
            }
        }
    }

    fn finish_claimed(&self, claimed: &[String], status: Status, code: Option<u16>) {
        let db = self.db.lock().unwrap();
        for url in claimed {
            if let Err(e) = db.set_status_by_url(url, status, code) {
                log::error!("Cannot update {url}: {e}");
            }
        }
    }

    /// Fetch one queued URL and record the outcome.
    async fn process(self: Arc<Self>, item: QueuedUrl) {
        self.job(|j| j.items_downloaded += 1);
        self.update_ignores();
        if !self.accept_url(&item.url) {
            self.check_in(item.id, Status::Skipped, None, false);
            return;
        }

        let mut claimed = Vec::new();
        let result =
            match tokio::time::timeout(SESSION_TIMEOUT, self.fetch(&item, &mut claimed)).await {
                Ok(r) => r,
                Err(_) => Err(FetchError {
                    kind: ErrorKind::Network,
                    message: "session timed out".into(),
                }),
            };
        match result {
            Ok(fetched) => {
                let code = fetched.head.status;
                let status = if fetched.finished_early || code < 400 {
                    Status::Done
                } else if self.cfg.permanent_error_codes.contains(&code) {
                    Status::Skipped
                } else {
                    self.errors.server.fetch_add(1, Ordering::Relaxed);
                    Status::Error
                };
                if status == Status::Error {
                    // The redirect targets ended in this error; they are retried with the item.
                    self.finish_claimed(&claimed, Status::Todo, None);
                    self.retry_or_fail(&item, Some(code));
                } else {
                    self.finish_claimed(&claimed, status, Some(code));
                    if (200..300).contains(&code) && !fetched.finished_early {
                        self.scrape(&item, &fetched);
                    }
                    self.check_in(item.id, status, Some(code), true);
                }
            }
            Err(e) => {
                log::debug!("Error fetching {}: {e}", item.url);
                self.errors.count(e.kind);
                if e.kind == ErrorKind::Io {
                    log::error!("{e}");
                    if !self.stopping.swap(true, Ordering::SeqCst) {
                        log::error!("Stopping the crawl because output cannot be written");
                    }
                }
                self.handle_result(&item.url, None, Some(&e));
                self.finish_claimed(&claimed, Status::Todo, None);
                self.retry_or_fail(&item, None);
            }
        }
        let delay = self.wait_time();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }

    fn retry_or_fail(&self, item: &QueuedUrl, code: Option<u16>) {
        let db = self.db.lock().unwrap();
        let result = if item.try_count + 1 < self.cfg.engine.tries {
            // Retries go to the end of the queue.
            db.requeue_at_end(item.id, code)
        } else {
            db.check_in(item.id, Status::Error, code, true)
        };
        if let Err(e) = result {
            drop(db);
            log::error!("Cannot update {}: {e}", item.url);
        }
    }

    fn check_in(&self, id: i64, status: Status, code: Option<u16>, tried: bool) {
        let result = self.db.lock().unwrap().check_in(id, status, code, tried);
        if let Err(e) = result {
            log::error!("Cannot update the URL table: {e}");
        }
    }
}

fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Run a crawl in an already prepared DIR. Returns the exit code.
pub async fn run_crawl(cfg: CrawlConfig) -> i32 {
    match run_crawl_inner(cfg).await {
        Ok(code) => code,
        Err(e) => {
            log::error!("{e}");
            1
        }
    }
}

async fn run_crawl_inner(cfg: CrawlConfig) -> anyhow::Result<i32> {
    let dir = cfg.working_dir.clone();
    let ident = std::fs::read_to_string(cf(&dir, "id"))?.trim().to_string();
    let start_url = std::fs::read_to_string(cf(&dir, "start_url"))?
        .trim()
        .to_string();
    let started_at = unix_time_f64(std::fs::metadata(cf(&dir, "start_url"))?.modified()?);

    let db = UrlTable::open(&cf(&dir, "wpull.db"))?;
    // URLs restored from wpull.db are dequeued without being queued again.
    let pending = db.count(Status::Todo)? + db.count(Status::InProgress)?;
    db.release_in_progress()?;

    let job = Arc::new(Mutex::new(JobData {
        ident: ident.clone(),
        url: start_url.clone(),
        started_at,
        resumed_at: unix_time_f64(std::time::SystemTime::now()),
        max_content_length: -1,
        suppress_ignore_reports: true,
        video: true,
        scrape: true,
        concurrency: 2,
        bytes_downloaded: 0,
        items_queued: pending,
        items_downloaded: 0,
        delay_min: 0,
        delay_max: 0,
        r1xx: 0,
        r2xx: 0,
        r3xx: 0,
        r4xx: 0,
        r5xx: 0,
        runk: 0,
    }));
    let (dashboard, rx) = Dashboard::new(job.clone());
    let dashboard = console::set_dashboard(dashboard);
    let sender = tokio::spawn(crate::dashboard_client::sender(
        cfg.ws_url.clone(),
        start_url.clone(),
        rx,
    ));
    log::debug!("Dashboard target is {}", cfg.ws_url);
    console::set_log_file(open_append(&cf(&dir, "wpull.log"))?);
    log::info!("Starting crawl {ident} of {start_url}");

    let mut warcinfo = vec![
        (
            "software".to_string(),
            format!(
                "grab-site/{} (+https://github.com/goodvids56/grab-site-rust)",
                crate::VERSION
            ),
        ),
        ("format".to_string(), "WARC File Format 1.0".to_string()),
        (
            "conformsTo".to_string(),
            "http://bibnum.bnf.fr/WARC/WARC_ISO_28500_version1_latestdraft.pdf".to_string(),
        ),
        ("robots".to_string(), "off".to_string()),
        (
            "grab-site-command-line".to_string(),
            cfg.command_line.replace(['\r', '\n'], " "),
        ),
    ];
    warcinfo.extend(cfg.engine.warc_headers.iter().cloned());

    // Segments uploaded (and maybe deleted) by an earlier run keep their numbers.
    let uploaded_record = cf(&dir, crate::ia::UPLOADED_FILE);
    let uploaded = crate::ia::read_uploaded(&uploaded_record);
    let uploads = cfg.upload.as_ref().map(|u| {
        log::info!("Uploading to archive.org item {}", u.uploader.details_url());
        let queue = crate::ia::UploadQueue::start(
            u.uploader.clone(),
            Some(uploaded_record.clone()),
            u.at_end,
        );
        if cfg.resume && u.files.warc {
            let mut dirs = vec![dir.as_path()];
            if let Some(d) = &cfg.finished_warc_dir {
                dirs.push(d);
            }
            for path in unuploaded_segments(&dirs, &cfg.warc_name, &uploaded) {
                log::info!("{} was not uploaded by the interrupted run", path.display());
                let _ = queue.sender().send(path);
            }
        }
        queue
    });
    let upload = cfg.upload.clone();
    let notify = match (&cfg.upload, &uploads) {
        (Some(u), Some(queue)) => Some(crate::warc::FinishedFiles {
            tx: queue.sender(),
            warc: u.files.warc,
            meta: u.files.meta,
            cdx: u.files.cdx,
        }),
        _ => None,
    };
    let warc = WarcWriter::open(WarcConfig {
        prefix: dir.join(&cfg.warc_name),
        max_size: cfg.warc_max_size,
        compress: cfg.engine.warc_compression,
        cdx: true,
        move_to: cfg.finished_warc_dir.clone(),
        warcinfo,
        notify,
        taken_names: uploaded,
    })?;

    let cookies = CookieJar::new();
    cookies.load_netscape(crate::assets::DEFAULT_COOKIES);
    for path in &cfg.engine.load_cookies {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("--load-cookies {path}: {e}"))?;
        cookies.load_netscape(&text);
    }
    // A resumed crawl keeps the cookies the interrupted run had collected.
    if cfg.resume {
        if let Ok(text) = std::fs::read_to_string(cf(&dir, "cookies.txt")) {
            cookies.load_netscape(&text);
        }
    }

    let dupes: Option<Box<dyn Dupes>> = if cfg.dupespotter {
        Some(Box::new(
            DupesOnDisk::open(&cf(&dir, "dupes_db"))
                .map_err(|e| anyhow::anyhow!("cannot open dupes_db: {e}"))?,
        ))
    } else {
        None
    };

    let url_opts = UrlOptions {
        strip_session_id: cfg.engine.strip_session_id,
        escaped_fragment: cfg.engine.escaped_fragment,
    };
    let raw_start_urls = read_start_urls(&dir);
    let mut scope = Scope::default();
    let mut seeds = Vec::new();
    for raw in &raw_start_urls {
        let netloc = raw_netloc(raw);
        // An empty netloc would expand {any_start_netloc} into a pattern that
        // matches every URL without a host.
        if !netloc.is_empty() {
            scope.netlocs.insert(netloc.to_string());
        }
        match normalize(raw, &url_opts) {
            Some(u) => {
                scope.start_urls.insert(u.to_string());
                scope.add_root(&u);
                seeds.push(u);
            }
            None => log::warn!("Skipping start URL that is not an http:// or https:// URL: {raw}"),
        }
    }
    if let Ok(text) = std::fs::read_to_string(cf(&dir, "start_url_redirects")) {
        for line in split_url_lines(&text) {
            if let Some(u) = normalize(&line, &url_opts) {
                scope.add_root(&u);
            }
        }
    }

    let w = |name: &str| FileChangedWatcher::new(cf(&dir, name));
    let crawl = Arc::new(Crawl {
        http: HttpClient::new(HttpOptions {
            dns_timeout: Duration::from_secs_f64(cfg.engine.dns_timeout),
            connect_timeout: Duration::from_secs_f64(cfg.engine.connect_timeout),
            read_timeout: Duration::from_secs_f64(cfg.engine.read_timeout),
            inet4_only: cfg.engine.inet4_only,
        }),
        url_opts,
        db: Mutex::new(db),
        warc: Arc::new(Mutex::new(warc)),
        cookies,
        dupes,
        stats: StatCache::new(),
        policy: Mutex::new(Policy {
            igsets: w("igsets"),
            ignores_file: w("ignores"),
            delay: w("delay"),
            concurrency: w("concurrency"),
            max_content_length: w("max_content_length"),
            ignores: Arc::new(CombinedRegexp::empty()),
            scrapers_removed: false,
            scrape_restore_warned: false,
        }),
        job,
        dashboard,
        scope: RwLock::new(scope),
        skipped_videos: Mutex::new(open_append(&cf(&dir, "skipped_videos"))?),
        skipped_max_content_length: Mutex::new(open_append(&cf(
            &dir,
            "skipped_max_content_length",
        ))?),
        igset_downloads: Arc::default(),
        igset_downloaded: Arc::default(),
        stopping: AtomicBool::new(false),
        errors: ErrorCounts::default(),
        temp_dir: dir.join("temp"),
        cfg,
    });

    crawl.update_ignores();
    crawl.update_delay();
    crawl.update_concurrency();
    crawl.update_max_content_length();

    // Queue the start URLs (a resumed crawl already has them).
    let mut new_urls: Vec<NewUrl> = seeds
        .iter()
        .map(|u| NewUrl {
            url: u.to_string(),
            parent_url: None,
            root_url: None,
            level: 0,
            inline_level: None,
            link_type: Some(LinkType::Html),
        })
        .collect();
    if crawl.cfg.recursive && crawl.cfg.sitemaps {
        let mut roots = BTreeSet::new();
        for u in &seeds {
            roots.insert((
                u.clone(),
                u.join("/robots.txt").ok(),
                u.join("/sitemap.xml").ok(),
            ));
        }
        for (start, robots, sitemap) in roots {
            for (u, lt) in [(robots, LinkType::File), (sitemap, LinkType::Sitemap)] {
                let Some(u) = u else { continue };
                if crawl.accept_url(u.as_str()) {
                    new_urls.push(NewUrl {
                        url: u.to_string(),
                        parent_url: Some(start.to_string()),
                        root_url: Some(start.to_string()),
                        level: 1,
                        inline_level: None,
                        link_type: Some(lt),
                    });
                }
            }
        }
    }
    crawl.queue(&new_urls);

    // Signals: ctrl-c stops after the in-progress downloads; SIGTERM (or, on
    // Windows, ctrl-break and closing the console) stops now.
    let force = Arc::new(Notify::new());
    let forced = Arc::new(AtomicBool::new(false));
    // Set once the crawl is over and only uploads are left: then ctrl-c
    // stops the uploads too.
    let only_uploading = Arc::new(AtomicBool::new(false));
    {
        let dir = dir.clone();
        let force = force.clone();
        let forced = forced.clone();
        let only_uploading = only_uploading.clone();
        tokio::spawn(async move {
            let Ok(mut signals) = StopSignals::new() else {
                return;
            };
            while let Some(request) = signals.recv().await {
                let request = match request {
                    StopRequest::Graceful(name) if only_uploading.load(Ordering::SeqCst) => {
                        StopRequest::Now(name)
                    }
                    r => r,
                };
                match request {
                    StopRequest::Graceful(name) => {
                        log::info!("{name} received; stopping after in-progress downloads");
                        print_to_terminal(
                            "\n^C detected, creating 'stop' file, please wait for exit...",
                        );
                        let _ = std::fs::write(cf(&dir, "stop"), b"");
                    }
                    StopRequest::Now(name) => {
                        log::warn!("{name} received; stopping now");
                        forced.store(true, Ordering::SeqCst);
                        force.notify_one();
                    }
                }
            }
        });
    }

    let mut tasks: JoinSet<()> = JoinSet::new();
    loop {
        if forced.load(Ordering::SeqCst) {
            // In-progress URLs stay in_progress, so --resume fetches them again.
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            break;
        }
        if !crawl.stopping.load(Ordering::SeqCst)
            && crawl.should_stop()
            && !crawl.stopping.swap(true, Ordering::SeqCst)
        {
            log::info!("Stop file found; stopping");
        }
        let concurrency = crawl.job(|j| j.concurrency) as usize;
        while !crawl.stopping.load(Ordering::SeqCst) && tasks.len() < concurrency {
            let next = crawl.db.lock().unwrap().check_out();
            match next {
                Ok(Some(item)) => {
                    tasks.spawn(crawl.clone().process(item));
                }
                Ok(None) => break,
                Err(e) => {
                    log::error!("Cannot read the URL table: {e}");
                    break;
                }
            }
        }
        if tasks.is_empty() {
            break;
        }
        tokio::select! {
            done = tasks.join_next() => {
                if let Some(Err(e)) = done {
                    if e.is_panic() {
                        log::error!("A fetch failed unexpectedly: {e}");
                    }
                }
            }
            _ = force.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
    }

    // Shut down: close the WARC, save cookies, report.
    let log_path = cf(&dir, "wpull.log");
    let finish = {
        let warc = crawl.warc.clone();
        tokio::task::spawn_blocking(move || {
            let mut warc = warc.lock().unwrap();
            let result = warc.finish(Some(&log_path));
            warc.stop_reporting();
            result
        })
        .await
    };
    if let Ok(Err(e)) | Err(e) = finish.map_err(std::io::Error::other) {
        log::error!("Cannot finish the WARC files: {e}");
        crawl.errors.io.fetch_add(1, Ordering::Relaxed);
    }
    if let Err(e) = std::fs::write(cf(&dir, "cookies.txt"), crawl.cookies.to_netscape()) {
        log::error!("Cannot save cookies: {e}");
    }
    let mut code = crawl.errors.exit_code();
    if let (Some(queue), Some(upload)) = (uploads, &upload) {
        let item = &upload.uploader.options.item;
        let retry_hint = format!(
            "run grab-site --resume --upload-to-ia (with the same --ia-* options) on {}, or upload them with gs-ia-upload upload --ia-item {item} FILE...",
            dir.display()
        );
        let failed = if forced.load(Ordering::SeqCst) {
            queue.abort();
            None
        } else {
            only_uploading.store(true, Ordering::SeqCst);
            log::info!("Waiting for the uploads to archive.org to finish (ctrl-c to stop them)");
            tokio::select! {
                failed = queue.finish() => Some(failed),
                _ = force.notified() => None,
            }
        };
        match failed {
            None => log::warn!("Uploads to archive.org were stopped; to finish them, {retry_hint}"),
            Some(failed) if failed.is_empty() => {
                log::info!("All uploads finished: {}", upload.uploader.details_url())
            }
            Some(failed) => {
                log::error!(
                    "{} file(s) could not be uploaded to archive.org: {}",
                    failed.len(),
                    failed
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                log::error!("To try again, {retry_hint}");
                if code == 0 {
                    code = 1;
                }
            }
        }
    }
    log::info!("");
    log::info!("Finished grab {ident} {start_url} with exit code {code}");
    log::info!("Output is in directory:\n{}", dir.display());
    // Give the dashboard a moment to receive the last events.
    if crate::dashboard_client::is_connected() {
        crawl.dashboard.drain(Duration::from_secs(2)).await;
    }
    sender.abort();
    Ok(code)
}

/// What a signal asks the crawl to do, with the signal's name for the log.
enum StopRequest {
    /// Stop after the in-progress downloads, as if DIR/stop had been created.
    Graceful(&'static str),
    /// Stop now; in-progress URLs are fetched again by --resume.
    Now(&'static str),
}

/// The signals that stop a crawl: SIGINT and SIGTERM.
#[cfg(unix)]
struct StopSignals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl StopSignals {
    fn new() -> std::io::Result<StopSignals> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(StopSignals {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn recv(&mut self) -> Option<StopRequest> {
        tokio::select! {
            r = self.interrupt.recv() => r.map(|()| StopRequest::Graceful("SIGINT")),
            r = self.terminate.recv() => r.map(|()| StopRequest::Now("SIGTERM")),
        }
    }
}

/// The console events that stop a crawl: ctrl-c stops gracefully, like
/// SIGINT; ctrl-break, closing the console window, logging off and shutting
/// down stop now, like SIGTERM.
#[cfg(windows)]
struct StopSignals {
    ctrl_c: tokio::signal::windows::CtrlC,
    ctrl_break: tokio::signal::windows::CtrlBreak,
    ctrl_close: tokio::signal::windows::CtrlClose,
    ctrl_logoff: tokio::signal::windows::CtrlLogoff,
    ctrl_shutdown: tokio::signal::windows::CtrlShutdown,
}

#[cfg(windows)]
impl StopSignals {
    fn new() -> std::io::Result<StopSignals> {
        use tokio::signal::windows;
        Ok(StopSignals {
            ctrl_c: windows::ctrl_c()?,
            ctrl_break: windows::ctrl_break()?,
            ctrl_close: windows::ctrl_close()?,
            ctrl_logoff: windows::ctrl_logoff()?,
            ctrl_shutdown: windows::ctrl_shutdown()?,
        })
    }

    async fn recv(&mut self) -> Option<StopRequest> {
        tokio::select! {
            r = self.ctrl_c.recv() => r.map(|()| StopRequest::Graceful("Ctrl+C")),
            r = self.ctrl_break.recv() => r.map(|()| StopRequest::Now("Ctrl+Break")),
            r = self.ctrl_close.recv() => r.map(|()| StopRequest::Now("Console close")),
            r = self.ctrl_logoff.recv() => r.map(|()| StopRequest::Now("Logoff")),
            r = self.ctrl_shutdown.recv() => r.map(|()| StopRequest::Now("Shutdown")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::parse_head;

    fn head(s: &str) -> ResponseHead {
        parse_head(s.as_bytes().to_vec()).unwrap()
    }

    #[test]
    fn icy_detection() {
        assert_eq!(
            find_icy_reason(&head("ICY 200 OK\r\n\r\n")),
            Some("[icy version]")
        );
        assert_eq!(
            find_icy_reason(&head("HTTP/1.0 200 OK\r\nIcy-MetaInt: 1\r\n\r\n")),
            Some("[icy field]")
        );
        assert_eq!(
            find_icy_reason(&head("HTTP/1.0 200 OK\r\nx-audiocast-name: 1\r\n\r\n")),
            Some("[icy field]")
        );
        assert_eq!(
            find_icy_reason(&head("HTTP/1.0 200 OK\r\nserver: Icecast 2.4\r\n\r\n")),
            Some("[icy server]")
        );
        assert_eq!(
            find_icy_reason(&head(
                "HTTP/1.0 200 OK\r\nX-Icy: 1\r\nServer: nginx\r\n\r\n"
            )),
            None
        );
    }

    #[test]
    fn video_content_type() {
        assert!(has_content_type_video(&head(
            "HTTP/1.1 200 OK\r\ncontent-type: Video/MP4\r\n\r\n"
        )));
        assert!(!has_content_type_video(&head(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n"
        )));
    }

    #[test]
    fn exit_codes_prefer_server_errors() {
        let e = ErrorCounts::default();
        assert_eq!(e.exit_code(), 0);
        e.count(ErrorKind::Network);
        assert_eq!(e.exit_code(), 4);
        e.server.fetch_add(1, Ordering::Relaxed);
        assert_eq!(e.exit_code(), 8);
    }

    #[test]
    fn start_urls_from_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("all_start_urls"),
            "http://a/\n\n  \nhttp://b/\n",
        )
        .unwrap();
        assert_eq!(read_start_urls(dir.path()), vec!["http://a/", "http://b/"]);
        std::fs::write(dir.path().join("all_start_urls"), "").unwrap();
        assert!(read_start_urls(dir.path()).is_empty());
        std::fs::write(dir.path().join("input_file"), "http://c/\n").unwrap();
        assert_eq!(read_start_urls(dir.path()), vec!["http://c/"]);
    }

    #[test]
    fn content_decoding() {
        use flate2::write::GzEncoder;
        let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"<a href=x>").unwrap();
        let data = gz.finish().unwrap();
        let h = head("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n");
        assert_eq!(decode_content(&h, &data), b"<a href=x>");
        let plain = head("HTTP/1.1 200 OK\r\n\r\n");
        assert_eq!(decode_content(&plain, b"abc"), b"abc");
        assert_eq!(decode_content(&h, b"not gzip"), b"not gzip");
    }
}
