//! `grab-site --gui`: a page in the web browser for starting crawls, watching
//! their output, changing their control files, and stopping and resuming them.
//!
//! Each crawl is a child grab-site process, started in the directory that
//! `--gui` was started in, with the options chosen on the page.
//!
//! The page is served on 127.0.0.1 only. Because the API starts processes, every
//! API request must carry the secret token from the page's address in the
//! X-Grab-Site-Token header, and every request must name 127.0.0.1 or localhost
//! in its Host header. So neither another web site open in the same browser
//! (which cannot send that header without a CORS preflight that is never
//! answered) nor a DNS rebinding attack can reach it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path as UrlPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use clap::CommandFactory;
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::Notify;

use crate::cli::{self, Args};
use crate::setup::{absolute, file_url, warc_name};
use crate::util::{is_http_url, parse_delay};

/// The request header that must hold the token.
pub const TOKEN_HEADER: &str = "x-grab-site-token";

/// Lines of output kept for each crawl; older lines are dropped.
pub const LOG_LINES: usize = 2000;

/// Longest output line kept, in characters; the rest of a longer line is cut.
const MAX_LINE_CHARS: usize = 8192;

/// Options that resuming a crawl takes from its directory, so they are left
/// out of its command line: what it crawls and where, and the settings kept in
/// control files. Repeating those would undo changes made during the crawl.
const NOT_FOR_RESUME: &[&str] = &[
    "start_url",
    "input_file",
    "id",
    "dir",
    "resume",
    "upload_only",
    // Control files; the same options as in cli::Explicit.
    "concurrency",
    "concurrent",
    "delay",
    "max_content_length",
    "igsets",
    "ignore_sets",
    "no_global_igset",
    "video",
    "no_video",
    "igon",
    "igoff",
    "import_ignores",
    "ignore",
];

/// A crawl to start: the arguments for grab-site (after the program name),
/// the crawl directory they will use, and a name for the page to show.
#[derive(Debug, PartialEq)]
pub struct Prepared {
    pub argv: Vec<String>,
    pub dir: PathBuf,
    pub label: String,
}

fn parse(argv: &[String]) -> Result<Args, String> {
    cli::parse_from(std::iter::once("grab-site".to_string()).chain(argv.iter().cloned()))
        .map(|(args, _)| args)
        .map_err(|e| e.render().to_string().trim_end().to_string())
}

/// Build the command line for a crawl from the options the page chose, the
/// start URLs, and the extra options typed in shell syntax, checking it the way
/// grab-site's own command line is checked.
///
/// Without --dir, the crawl gets the directory grab-site would choose, made
/// from `today` (YYYY-MM-DD, UTC) and an id from `new_id` (or --id), and both
/// are passed on the command line so the page knows the directory and can
/// stop the crawl with DIR/stop.
pub fn prepare(
    options: &[String],
    urls: &[String],
    extra: &str,
    cwd: &Path,
    today: &str,
    new_id: impl FnOnce() -> String,
) -> Result<Prepared, String> {
    let mut argv: Vec<String> = options.to_vec();
    argv.extend(shell_words::split(extra).map_err(|e| format!("Extra options: {e}"))?);
    let urls: Vec<String> = urls
        .iter()
        .map(|u| u.trim())
        .filter(|u| !u.is_empty())
        .map(String::from)
        .collect();
    // After "--", a URL is never taken for an option.
    let mut tail = Vec::new();
    if urls.iter().any(|u| u.starts_with('-')) {
        tail.push("--".to_string());
    }
    tail.extend(urls);

    let full: Vec<String> = argv.iter().chain(&tail).cloned().collect();
    let args = parse(&full)?;
    if args.gui {
        return Err("--gui cannot be used for a crawl".into());
    }
    if args.resume || args.upload_only {
        let Some(dir) = &args.dir else {
            return Err("--resume and --upload-only require --dir".into());
        };
        let what = if args.upload_only { "Upload" } else { "Resume" };
        return Ok(Prepared {
            dir: cwd.join(dir),
            label: format!("{what} {dir}"),
            argv: full,
        });
    }
    let claim = match (args.start_url.first(), &args.input_file) {
        (Some(_), Some(_)) => {
            return Err("Give either start URLs or an input file, not both".into());
        }
        (None, None) => return Err("Give a start URL or an input file".into()),
        (Some(url), None) => url.clone(),
        (None, Some(f)) if is_http_url(f) => f.clone(),
        // As grab-site names the directory for a local input file.
        (None, Some(f)) => file_url(&absolute(f)),
    };
    let label = match (args.start_url.len(), &args.input_file) {
        (0, Some(f)) => f.clone(),
        (1, _) => claim.clone(),
        (n, _) => format!("{claim} (and {} more)", n - 1),
    };
    if let Some(dir) = &args.dir {
        return Ok(Prepared {
            dir: cwd.join(dir),
            label,
            argv: full,
        });
    }
    let id = args.id.clone().unwrap_or_else(new_id);
    let name = warc_name(&claim, today, &id);
    argv.push(format!("--dir={name}"));
    if args.id.is_none() {
        argv.push(format!("--id={id}"));
    }
    argv.extend(tail);
    Ok(Prepared {
        dir: cwd.join(name),
        label,
        argv,
    })
}

/// The command line that resumes a crawl started with `argv` in `dir`: the
/// same options, without the start URLs and the options that --resume reads
/// from the directory.
pub fn resume_argv(argv: &[String], dir: &Path) -> Vec<String> {
    let cmd = Args::command();
    let mut out = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let word = &argv[i];
        if word == "--" {
            break; // Only start URLs follow.
        }
        let (arg, inline_value) = if let Some(rest) = word.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((name, _)) => (name, true),
                None => (rest, false),
            };
            (
                cmd.get_arguments().find(|a| a.get_long() == Some(name)),
                inline,
            )
        } else if word.len() > 1 && word.starts_with('-') {
            let short = word.chars().nth(1);
            (
                cmd.get_arguments().find(|a| a.get_short() == short),
                word.chars().count() > 2,
            )
        } else {
            i += 1; // A start URL.
            continue;
        };
        let takes_value = arg.is_some_and(|a| a.get_action().takes_values());
        let used = if takes_value && !inline_value { 2 } else { 1 };
        let end = (i + used).min(argv.len());
        if !arg.is_some_and(|a| NOT_FOR_RESUME.contains(&a.get_id().as_str())) {
            out.extend(argv[i..end].iter().cloned());
        }
        i = end;
    }
    out.push("--resume".into());
    out.push(format!("--dir={}", dir.display()));
    out
}

/// Quote a word for a POSIX shell, only when it needs quoting (as the page does).
fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-+=.,/:@%".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Quote words for showing a command line; the crawl is started without a shell.
pub fn command_line(argv: &[String]) -> String {
    std::iter::once("grab-site".to_string())
        .chain(argv.iter().map(|w| shell_quote(w)))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobState {
    Running,
    Stopping,
    Finished,
    Failed,
    Killed,
}

impl JobState {
    fn name(self) -> &'static str {
        match self {
            JobState::Running => "running",
            JobState::Stopping => "stopping",
            JobState::Finished => "finished",
            JobState::Failed => "failed",
            JobState::Killed => "killed",
        }
    }
    fn running(self) -> bool {
        matches!(self, JobState::Running | JobState::Stopping)
    }
}

struct Job {
    n: u64,
    /// Whether this is a grab-site --upload-only job rather than a crawl.
    upload: bool,
    /// The crawl's id, when known.
    ident: Option<String>,
    argv: Vec<String>,
    command: String,
    label: String,
    dir: PathBuf,
    started_at: f64,
    pid: Option<u32>,
    state: JobState,
    exit_code: Option<i32>,
    kill: Arc<Notify>,
    /// (sequence number, from stderr, text)
    lines: VecDeque<(u64, bool, String)>,
    next_seq: u64,
}

impl Job {
    fn summary(&self) -> Value {
        json!({
            "n": self.n,
            "kind": if self.upload { "upload" } else { "crawl" },
            "ident": self.ident,
            "label": self.label,
            "dir": self.dir.display().to_string(),
            "command": self.command,
            "state": self.state.name(),
            "exit_code": self.exit_code,
            "started_at": self.started_at,
            "pid": self.pid,
            "last_seq": self.next_seq.checked_sub(1),
        })
    }
}

pub struct Gui {
    token: String,
    port: u16,
    cwd: PathBuf,
    exe: PathBuf,
    jobs: Mutex<Vec<Job>>,
    next_n: AtomicU64,
    gs_server: Mutex<Option<std::process::Child>>,
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where gs-server is: next to grab-site, named the way grab-site is. Android
/// only runs programs that an app packages as native libraries, so there
/// grab-site is libgrab-site.so and gs-server is libgs-server.so.
fn gs_server_path(exe: &Path) -> PathBuf {
    let packaged = exe
        .file_name()
        .is_some_and(|name| name == "libgrab-site.so");
    exe.with_file_name(if packaged {
        "libgs-server.so".to_string()
    } else {
        format!("gs-server{}", std::env::consts::EXE_SUFFIX)
    })
}

/// The dashboard's address, from GRAB_SITE_HOST and GRAB_SITE_PORT, as crawls find it.
fn dashboard_addr() -> Option<(String, u16)> {
    let host = std::env::var("GRAB_SITE_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = *crate::parse_ports(&crate::grab_site_port_env())
        .ok()?
        .first()?;
    Some((host, port))
}

impl Gui {
    pub fn new(token: String, port: u16, cwd: PathBuf, exe: PathBuf) -> Gui {
        Gui {
            token,
            port,
            cwd,
            exe,
            jobs: Mutex::new(Vec::new()),
            next_n: AtomicU64::new(1),
            gs_server: Mutex::new(None),
        }
    }

    /// Refuse a request that does not name this server in Host (and Origin,
    /// when sent), or, for the API, lacks the token.
    fn check(&self, headers: &HeaderMap, api: bool) -> Result<(), Response> {
        let ours = |value: Option<&HeaderValue>, prefix: &str| {
            let value = value.and_then(|v| v.to_str().ok()).unwrap_or("");
            [
                format!("{prefix}127.0.0.1:{}", self.port),
                format!("{prefix}localhost:{}", self.port),
            ]
            .contains(&value.to_string())
        };
        if !ours(headers.get(header::HOST), "") {
            return Err(error(StatusCode::FORBIDDEN, "Open the page at 127.0.0.1"));
        }
        if headers.contains_key(header::ORIGIN) && !ours(headers.get(header::ORIGIN), "http://") {
            return Err(error(
                StatusCode::FORBIDDEN,
                "Requests from other sites are refused",
            ));
        }
        if api {
            let given = headers
                .get(TOKEN_HEADER)
                .map(|v| v.as_bytes())
                .unwrap_or(b"");
            // Compare every byte, so the time taken says nothing about the token.
            let same = given.len() == self.token.len()
                && given
                    .iter()
                    .zip(self.token.as_bytes())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0;
            if !same {
                return Err(error(
                    StatusCode::FORBIDDEN,
                    "Wrong or missing token; open the address that grab-site --gui printed",
                ));
            }
        }
        Ok(())
    }

    fn with_job<T>(&self, n: u64, f: impl FnOnce(&mut Job) -> T) -> Option<T> {
        self.jobs
            .lock()
            .unwrap()
            .iter_mut()
            .find(|j| j.n == n)
            .map(f)
    }

    fn push_line(&self, n: u64, from_stderr: bool, text: String) {
        self.with_job(n, |job| {
            job.lines.push_back((job.next_seq, from_stderr, text));
            job.next_seq += 1;
            while job.lines.len() > LOG_LINES {
                job.lines.pop_front();
            }
        });
    }

    /// Start a crawl; returns its number.
    pub fn spawn(self: &Arc<Self>, p: Prepared) -> Result<u64, String> {
        let mut cmd = tokio::process::Command::new(&self.exe);
        cmd.args(&p.argv)
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Cannot start {}: {e}", self.exe.display()))?;
        let n = self.next_n.fetch_add(1, Ordering::SeqCst);
        let kill = Arc::new(Notify::new());
        let command = command_line(&p.argv);
        let parsed = parse(&p.argv).ok();
        let upload = parsed.as_ref().is_some_and(|a| a.upload_only);
        // A new crawl is given its id; a resumed one has it in DIR.
        let ident = parsed.and_then(|a| a.id).or_else(|| {
            std::fs::read_to_string(p.dir.join("id"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
        let what = if upload { "upload" } else { "crawl" };
        println!("Started {what} {n}: {command}");
        self.jobs.lock().unwrap().push(Job {
            n,
            upload,
            ident,
            argv: p.argv,
            command,
            label: p.label,
            dir: p.dir,
            started_at: now(),
            pid: child.id(),
            state: JobState::Running,
            exit_code: None,
            kill: kill.clone(),
            lines: VecDeque::new(),
            next_seq: 0,
        });
        if let Some(out) = child.stdout.take() {
            tokio::spawn(read_lines(self.clone(), n, out, false));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(read_lines(self.clone(), n, err, true));
        }
        let gui = self.clone();
        tokio::spawn(async move {
            let (status, killed) = tokio::select! {
                status = child.wait() => (status, false),
                _ = kill.notified() => {
                    let _ = child.start_kill();
                    (child.wait().await, true)
                }
            };
            let code = status.ok().and_then(|s| s.code());
            gui.with_job(n, |job| {
                job.exit_code = code;
                job.state = if killed {
                    JobState::Killed
                } else if code == Some(0) {
                    JobState::Finished
                } else {
                    JobState::Failed
                };
                let how = match code {
                    Some(c) => format!("exit code {c}"),
                    None => "no exit code".into(),
                };
                println!("Job {n} ({}) ended: {}, {how}", job.label, job.state.name());
            });
        });
        Ok(n)
    }

    /// Ask a running crawl to stop after its current downloads, as ctrl-c does.
    fn stop(&self, n: u64) -> Result<(), String> {
        self.with_job(n, |job| {
            if !job.state.running() {
                return Err("The crawl is not running".to_string());
            }
            if job.upload {
                return Err("An upload cannot be stopped gracefully; use Kill".to_string());
            }
            if !job.dir.is_dir() {
                return Err(format!(
                    "{} does not exist yet; use Kill to stop the crawl now",
                    job.dir.display()
                ));
            }
            std::fs::write(job.dir.join("stop"), b"")
                .map_err(|e| format!("Cannot create {}: {e}", job.dir.join("stop").display()))?;
            job.state = JobState::Stopping;
            Ok(())
        })
        .unwrap_or_else(|| Err("No such crawl".into()))
    }

    /// Stop every running crawl: gracefully with DIR/stop, or right away if it
    /// has no directory yet. Returns how many were running.
    fn stop_all(&self) -> usize {
        let running: Vec<(u64, bool)> = self
            .jobs
            .lock()
            .unwrap()
            .iter()
            .filter(|j| j.state.running())
            .map(|j| (j.n, j.dir.is_dir()))
            .collect();
        for &(n, has_dir) in &running {
            if !has_dir || self.stop(n).is_err() {
                self.with_job(n, |job| job.kill.notify_one());
            }
        }
        running.len()
    }

    /// Refuse to start a job in a directory that a running job uses.
    fn refuse_busy(&self, dir: &Path) -> Result<(), Response> {
        let busy = self
            .jobs
            .lock()
            .unwrap()
            .iter()
            .any(|j| j.state.running() && j.dir == dir);
        if busy {
            return Err(error(
                StatusCode::CONFLICT,
                format!("A crawl or upload is already running in {}", dir.display()),
            ));
        }
        Ok(())
    }

    fn running_count(&self) -> usize {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .filter(|j| j.state.running())
            .count()
    }
}

async fn read_lines(gui: Arc<Gui>, n: u64, stream: impl AsyncRead + Unpin, from_stderr: bool) {
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&buf);
        let text: String = text
            .trim_end_matches(['\n', '\r'])
            .chars()
            .take(MAX_LINE_CHARS)
            .collect();
        gui.push_line(n, from_stderr, text);
    }
}

type St = State<Arc<Gui>>;

async fn page(State(gui): St, req: Request) -> Response {
    if let Err(r) = gui.check(req.headers(), false) {
        return r;
    }
    let Some(asset) = crate::assets::lookup_gui(req.uri().path()) else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    (
        [
            (header::CONTENT_TYPE, asset.content_type),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; frame-ancestors 'none'; form-action 'none'",
            ),
        ],
        asset.body,
    )
        .into_response()
}

async fn info(State(gui): St, headers: HeaderMap) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let (dashboard_url, dashboard_up) = match dashboard_addr() {
        Some((host, port)) => {
            let up = tokio::time::timeout(
                Duration::from_millis(500),
                tokio::net::TcpStream::connect((host.as_str(), port)),
            )
            .await
            .is_ok_and(|r| r.is_ok());
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host
            };
            (Some(format!("http://{host}:{port}/")), up)
        }
        None => (None, false),
    };
    let ignore_sets: Vec<&str> = crate::assets::ignore_set_names()
        .into_iter()
        .filter(|n| *n != "global")
        .collect();
    Json(json!({
        "version": crate::VERSION,
        "cwd": gui.cwd.display().to_string(),
        "ignore_sets": ignore_sets,
        "dashboard_url": dashboard_url,
        "dashboard_up": dashboard_up,
        "gs_server_available": gs_server_path(&gui.exe).is_file(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct StartRequest {
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    extra: String,
}

async fn start(State(gui): St, headers: HeaderMap, Json(req): Json<StartRequest>) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let prepared = match prepare(
        &req.options,
        &req.urls,
        &req.extra,
        &gui.cwd,
        &today,
        random_hex,
    ) {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    if let Err(r) = gui.refuse_busy(&prepared.dir) {
        return r;
    }
    match gui.spawn(prepared) {
        Ok(n) => Json(json!({ "n": n })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn jobs(State(gui): St, headers: HeaderMap) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let list: Vec<Value> = gui.jobs.lock().unwrap().iter().map(Job::summary).collect();
    Json(json!({ "jobs": list })).into_response()
}

#[derive(Deserialize)]
struct LogQuery {
    after: Option<u64>,
}

async fn log(
    State(gui): St,
    headers: HeaderMap,
    UrlPath(n): UrlPath<u64>,
    Query(q): Query<LogQuery>,
) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    gui.with_job(n, |job| {
        let lines: Vec<Value> = job
            .lines
            .iter()
            .filter(|(seq, _, _)| q.after.is_none_or(|after| *seq > after))
            .map(|(seq, err, text)| json!([seq, err, text]))
            .collect();
        let first_seq = job.lines.front().map(|l| l.0);
        Json(json!({ "lines": lines, "first_seq": first_seq })).into_response()
    })
    .unwrap_or_else(|| error(StatusCode::NOT_FOUND, "No such crawl"))
}

async fn stop(State(gui): St, headers: HeaderMap, UrlPath(n): UrlPath<u64>) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    match gui.stop(n) {
        Ok(()) => Json(json!({})).into_response(),
        Err(e) => error(StatusCode::CONFLICT, e),
    }
}

async fn kill(State(gui): St, headers: HeaderMap, UrlPath(n): UrlPath<u64>) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    match gui.with_job(n, |job| {
        if job.state.running() {
            job.kill.notify_one();
            Ok(())
        } else {
            Err("The crawl is not running")
        }
    }) {
        Some(Ok(())) => Json(json!({})).into_response(),
        Some(Err(e)) => error(StatusCode::CONFLICT, e),
        None => error(StatusCode::NOT_FOUND, "No such crawl"),
    }
}

async fn resume(State(gui): St, headers: HeaderMap, UrlPath(n): UrlPath<u64>) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let found = gui.with_job(n, |job| {
        if job.state.running() {
            return Err("The crawl is still running".to_string());
        }
        if job.upload {
            // Try the upload again: files uploaded already are skipped.
            return Ok((job.argv.clone(), job.dir.clone(), job.label.clone()));
        }
        let argv = resume_argv(&job.argv, &job.dir);
        let label = format!("Resume {}", job.label.trim_start_matches("Resume "));
        Ok((argv, job.dir.clone(), label))
    });
    let (argv, dir, label) = match found {
        Some(Ok(found)) => found,
        Some(Err(e)) => return error(StatusCode::CONFLICT, e),
        None => return error(StatusCode::NOT_FOUND, "No such crawl"),
    };
    if let Err(e) = parse(&argv) {
        return error(StatusCode::BAD_REQUEST, e);
    }
    if let Err(r) = gui.refuse_busy(&dir) {
        return r;
    }
    match gui.spawn(Prepared { argv, dir, label }) {
        Ok(n) => Json(json!({ "n": n })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The command line that uploads the crawl started with `argv` in `dir`
/// with `--upload-only`, with the --ia-* options in `options`.
pub fn upload_argv(argv: &[String], dir: &Path, options: &[String]) -> Result<Vec<String>, String> {
    if let Some(bad) = options
        .iter()
        .find(|o| !o.starts_with("--ia-") && !o.starts_with("--no-ia-"))
    {
        return Err(format!("{bad:?} is not an --ia-* option"));
    }
    let mut out = vec![
        "--upload-only".to_string(),
        format!("--dir={}", dir.display()),
    ];
    // The crawl may have moved its WARCs there.
    if let Some(finished) = parse(argv).ok().and_then(|a| a.finished_warc_dir) {
        out.push(format!("--finished-warc-dir={finished}"));
    }
    out.extend(options.iter().cloned());
    parse(&out)?;
    Ok(out)
}

#[derive(Deserialize)]
struct UploadRequest {
    #[serde(default)]
    options: Vec<String>,
}

async fn upload(
    State(gui): St,
    headers: HeaderMap,
    UrlPath(n): UrlPath<u64>,
    Json(req): Json<UploadRequest>,
) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let found = gui.with_job(n, |job| {
        if job.upload {
            return Err((
                StatusCode::CONFLICT,
                "This is an upload, not a crawl".to_string(),
            ));
        }
        if job.state.running() {
            return Err((
                StatusCode::CONFLICT,
                "The crawl is still running".to_string(),
            ));
        }
        let argv = upload_argv(&job.argv, &job.dir, &req.options)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        let label = format!("Upload {}", job.label);
        Ok((argv, job.dir.clone(), label))
    });
    let (argv, dir, label) = match found {
        Some(Ok(found)) => found,
        Some(Err((status, e))) => return error(status, e),
        None => return error(StatusCode::NOT_FOUND, "No such crawl"),
    };
    if let Err(r) = gui.refuse_busy(&dir) {
        return r;
    }
    match gui.spawn(Prepared { argv, dir, label }) {
        Ok(n) => Json(json!({ "n": n })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The archive.org keys crawls will use, and where a login saves them.
fn ia_status() -> Value {
    let (source, problem) = match crate::ia::credentials_source() {
        Ok(source) => (Some(source), None),
        Err(problem) => (None, Some(problem)),
    };
    json!({
        "source": source,
        "problem": problem,
        "save_path": crate::ia::default_config_path().map(|p| p.display().to_string()),
    })
}

async fn get_ia(State(gui): St, headers: HeaderMap) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    Json(ia_status()).into_response()
}

#[derive(Deserialize)]
struct IaLogin {
    email: Option<String>,
    password: Option<String>,
    access: Option<String>,
    secret: Option<String>,
}

/// Save archive.org keys where `gs-ia-upload login` saves them: the keys
/// given, or those of the account an email address and password log in to.
async fn ia_login(State(gui): St, headers: HeaderMap, Json(req): Json<IaLogin>) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let given = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from)
    };
    let creds = match (
        given(&req.access),
        given(&req.secret),
        given(&req.email),
        &req.password,
    ) {
        (Some(access), Some(secret), _, _) => crate::ia::Credentials::new(&access, &secret),
        (None, None, Some(email), Some(password)) if !password.is_empty() => {
            crate::ia::login(&crate::ia::login_url(), &email, password).await
        }
        _ => Err("Give an email address and password, or an access key and secret key".into()),
    };
    let creds = match creds {
        Ok(c) => c,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let Some(path) = crate::ia::default_config_path() else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot find your home directory to save the keys in",
        );
    };
    if let Err(e) = crate::ia::save_config(&path, &creds) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Cannot save {}: {e}", path.display()),
        );
    }
    println!("Saved archive.org keys to {}", path.display());
    Json(ia_status()).into_response()
}

async fn dismiss(State(gui): St, headers: HeaderMap, UrlPath(n): UrlPath<u64>) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let mut jobs = gui.jobs.lock().unwrap();
    match jobs.iter().position(|j| j.n == n) {
        Some(i) if jobs[i].state.running() => {
            error(StatusCode::CONFLICT, "The crawl is still running")
        }
        Some(i) => {
            jobs.remove(i);
            Json(json!({})).into_response()
        }
        None => error(StatusCode::NOT_FOUND, "No such crawl"),
    }
}

fn job_dir(gui: &Gui, n: u64) -> Result<PathBuf, Response> {
    gui.with_job(n, |job| job.dir.clone())
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "No such crawl"))
}

async fn get_controls(State(gui): St, headers: HeaderMap, UrlPath(n): UrlPath<u64>) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let dir = match job_dir(&gui, n) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    Json(json!({
        "exists": dir.is_dir(),
        "ignores": read("ignores"),
        "delay": read("delay").map(|s| s.trim().to_string()),
        "concurrency": read("concurrency").map(|s| s.trim().to_string()),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct Controls {
    ignores: Option<String>,
    delay: Option<String>,
    concurrency: Option<String>,
}

/// Check new control file values; returns the files to write.
fn check_controls(c: &Controls) -> Result<Vec<(&'static str, String)>, String> {
    let mut files = Vec::new();
    if let Some(delay) = &c.delay {
        let delay = delay.trim();
        parse_delay(delay).map_err(|e| format!("Delay: {e}"))?;
        files.push(("delay", delay.to_string()));
    }
    if let Some(concurrency) = &c.concurrency {
        let concurrency = concurrency.trim();
        if !concurrency.parse::<u64>().is_ok_and(|n| n >= 1) {
            return Err(format!(
                "Concurrency: {concurrency:?} is not a whole number of at least 1"
            ));
        }
        files.push(("concurrency", concurrency.to_string()));
    }
    if let Some(ignores) = &c.ignores {
        let mut text = ignores.replace("\r\n", "\n");
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        files.push(("ignores", text));
    }
    Ok(files)
}

async fn set_controls(
    State(gui): St,
    headers: HeaderMap,
    UrlPath(n): UrlPath<u64>,
    Json(c): Json<Controls>,
) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let dir = match job_dir(&gui, n) {
        Ok(d) => d,
        Err(r) => return r,
    };
    if !dir.is_dir() {
        return error(
            StatusCode::CONFLICT,
            format!("{} does not exist yet", dir.display()),
        );
    }
    let files = match check_controls(&c) {
        Ok(f) => f,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    for (name, text) in files {
        if let Err(e) = std::fs::write(dir.join(name), text) {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Cannot write {}: {e}", dir.join(name).display()),
            );
        }
    }
    Json(json!({})).into_response()
}

async fn start_gs_server(State(gui): St, headers: HeaderMap) -> Response {
    if let Err(r) = gui.check(&headers, true) {
        return r;
    }
    let mut slot = gui.gs_server.lock().unwrap();
    if let Some(child) = slot.as_mut() {
        if child.try_wait().ok().flatten().is_none() {
            return error(StatusCode::CONFLICT, "gs-server is already running");
        }
    }
    let path = gs_server_path(&gui.exe);
    match std::process::Command::new(&path)
        .stdin(Stdio::null())
        .current_dir(&gui.cwd)
        .spawn()
    {
        Ok(child) => {
            println!("Started {}", path.display());
            *slot = Some(child);
            Json(json!({})).into_response()
        }
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Cannot start {}: {e}", path.display()),
        ),
    }
}

pub fn router(gui: Arc<Gui>) -> axum::Router {
    axum::Router::new()
        .route("/api/info", get(info))
        .route("/api/start", post(start))
        .route("/api/jobs", get(jobs))
        .route("/api/jobs/{n}/log", get(log))
        .route("/api/jobs/{n}/stop", post(stop))
        .route("/api/jobs/{n}/kill", post(kill))
        .route("/api/jobs/{n}/resume", post(resume))
        .route("/api/jobs/{n}/dismiss", post(dismiss))
        .route(
            "/api/jobs/{n}/controls",
            get(get_controls).post(set_controls),
        )
        .route("/api/jobs/{n}/upload", post(upload))
        .route("/api/ia", get(get_ia))
        .route("/api/ia/login", post(ia_login))
        .route("/api/gs-server", post(start_gs_server))
        .fallback(get(page))
        .with_state(gui)
}

/// Open url in the default web browser.
fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Wait for ctrl-c, then stop the running crawls and wait for them, unless
/// ctrl-c is pressed again.
async fn wait_to_quit(gui: Arc<Gui>) {
    let _ = tokio::signal::ctrl_c().await;
    let running = gui.stop_all();
    if running == 0 {
        return;
    }
    println!(
        "Stopping {running} running crawl(s) after their current downloads; press ctrl-c again to quit now"
    );
    let all_ended = async {
        while gui.running_count() > 0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        _ = all_ended => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

/// Run grab-site --gui. Returns the process exit code.
pub async fn run(args: &Args) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("ERROR: Cannot find the current directory: {e}");
            return 1;
        }
    };
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("ERROR: Cannot find the grab-site program: {e}");
            return 1;
        }
    };
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", args.gui_port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ERROR: Cannot listen on 127.0.0.1:{}: {e}", args.gui_port);
            return 1;
        }
    };
    let port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(e) => {
            eprintln!("ERROR: Cannot find the port listened on: {e}");
            return 1;
        }
    };
    let token = random_hex();
    let gui = Arc::new(Gui::new(token.clone(), port, cwd.clone(), exe));
    let url = format!("http://127.0.0.1:{port}/#token={token}");
    println!("grab-site GUI: {url}");
    println!(
        "Crawls run in {}. Keep this running while you use the page; press ctrl-c to quit.",
        cwd.display()
    );
    if !args.no_browser {
        if let Err(e) = open_browser(&url) {
            println!("Cannot open a web browser ({e}); open the address above.");
        }
    }
    tokio::select! {
        result = axum::serve(listener, router(gui.clone())) => {
            if let Err(e) = result {
                eprintln!("ERROR: The GUI server failed: {e}");
                return 1;
            }
        }
        () = wait_to_quit(gui.clone()) => {}
    }
    // A gs-server started from the page goes with it.
    if let Some(mut child) = gui.gs_server.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn prep(options: &[&str], urls: &[&str], extra: &str) -> Result<Prepared, String> {
        prepare(
            &s(options),
            &s(urls),
            extra,
            Path::new("/work"),
            "2026-12-10",
            || "0123456789abcdef0123456789abcdef".into(),
        )
    }

    #[test]
    fn gs_server_is_next_to_grab_site() {
        let name = format!("gs-server{}", std::env::consts::EXE_SUFFIX);
        assert_eq!(
            gs_server_path(&Path::new("bin").join("grab-site")),
            Path::new("bin").join(name)
        );
        // As packaged in the Android app.
        assert_eq!(
            gs_server_path(&Path::new("lib").join("libgrab-site.so")),
            Path::new("lib").join("libgs-server.so")
        );
    }

    #[test]
    fn prepare_names_the_directory_like_grab_site() {
        let p = prep(
            &["--concurrency=3"],
            &["https://example.com/a/"],
            "--no-video",
        )
        .unwrap();
        assert_eq!(
            p.argv,
            s(&[
                "--concurrency=3",
                "--no-video",
                "--dir=example.com-a-2026-12-10-01234567",
                "--id=0123456789abcdef0123456789abcdef",
                "https://example.com/a/",
            ])
        );
        assert_eq!(p.dir, Path::new("/work/example.com-a-2026-12-10-01234567"));
        assert_eq!(p.label, "https://example.com/a/");
    }

    #[test]
    fn prepare_keeps_a_given_dir_and_id() {
        let p = prep(&["--dir=mine"], &["http://e.com/", "http://f.com/"], "").unwrap();
        assert_eq!(p.argv, s(&["--dir=mine", "http://e.com/", "http://f.com/"]));
        assert_eq!(p.dir, Path::new("/work/mine"));
        assert_eq!(p.label, "http://e.com/ (and 1 more)");

        let p = prep(&[], &["http://e.com/"], "--id=feedface").unwrap();
        assert_eq!(
            p.argv,
            s(&[
                "--id=feedface",
                "--dir=e.com-2026-12-10-feedface",
                "http://e.com/"
            ])
        );

        let p = prep(&["--resume", "--dir=old"], &[], "").unwrap();
        assert_eq!(p.dir, Path::new("/work/old"));
        assert_eq!(p.label, "Resume old");
    }

    #[test]
    fn prepare_passes_urls_that_look_like_options_after_double_dash() {
        let p = prep(&["--dir=d"], &["-weird"], "").unwrap();
        assert_eq!(p.argv, s(&["--dir=d", "--", "-weird"]));
    }

    #[test]
    fn prepare_refuses_bad_command_lines() {
        for (options, urls, extra) in [
            (&[][..], &[][..], ""),
            (&["--input-file=x"], &["http://e.com/"], ""),
            (&["--concurrency=0"], &["http://e.com/"], ""),
            (&["--gui"], &[], ""),
            (&["--resume"], &[], ""),
            (&[], &["http://e.com/"], "--no-such-option"),
            (&[], &["http://e.com/"], "'unclosed"),
        ] {
            assert!(
                prep(options, urls, extra).is_err(),
                "{options:?} {urls:?} {extra:?}"
            );
        }
    }

    #[test]
    fn resume_drops_what_the_directory_holds() {
        let argv = s(&[
            "--concurrency",
            "3",
            "--id=abc",
            "-i",
            "list.txt",
            "--import-ignores=mine.txt",
            "--ignore=/a/",
            "--ignore",
            "-b",
            "--max-content-length",
            "-1",
            "--dir",
            "old",
            "--1",
            "--delay=5",
            "--concurrent=4",
            "--igsets=forums",
            "--ignore-sets=blogs",
            "--no-global-igset",
            "--video",
            "--no-video",
            "--igoff",
            "--ua",
            "me",
            "--wpull-args=--tries=2",
            "http://e.com/",
            "--",
            "-x",
        ]);
        assert_eq!(
            resume_argv(&argv, Path::new("/work/old")),
            s(&[
                "--1",
                "--ua",
                "me",
                "--wpull-args=--tries=2",
                "--resume",
                "--dir=/work/old",
            ])
        );
        let resumed = resume_argv(&s(&["--resume", "--dir=/a", "--1"]), Path::new("/a"));
        assert_eq!(resumed, s(&["--1", "--resume", "--dir=/a"]));
        assert!(parse(&resumed).is_ok());
        let cmd = Args::command();
        for id in NOT_FOR_RESUME {
            assert!(cmd.get_arguments().any(|a| a.get_id() == id), "{id}");
        }
    }

    #[test]
    fn upload_jobs() {
        let p = prep(&["--upload-only", "--dir=old", "--ia-item=x"], &[], "").unwrap();
        assert_eq!(p.dir, Path::new("/work/old"));
        assert_eq!(p.label, "Upload old");
        assert!(prep(&["--upload-only"], &[], "").is_err());

        let crawl = s(&["--finished-warc-dir=/done", "http://e.com/"]);
        let argv = upload_argv(
            &crawl,
            Path::new("/work/c"),
            &s(&["--ia-item=x", "--no-ia-derive"]),
        );
        assert_eq!(
            argv.unwrap(),
            s(&[
                "--upload-only",
                "--dir=/work/c",
                "--finished-warc-dir=/done",
                "--ia-item=x",
                "--no-ia-derive",
            ])
        );
        let argv = upload_argv(&s(&["http://e.com/"]), Path::new("/c"), &[]).unwrap();
        assert_eq!(argv, s(&["--upload-only", "--dir=/c"]));
        for bad in [&["--delay=5"][..], &["--ia-files=nope"], &["--ia-tries=0"]] {
            assert!(
                upload_argv(&crawl, Path::new("/c"), &s(bad)).is_err(),
                "{bad:?}"
            );
        }
        // Resuming leaves --upload-only out.
        assert_eq!(
            resume_argv(&s(&["--upload-only", "--dir=/c", "--1"]), Path::new("/c")),
            s(&["--1", "--resume", "--dir=/c"])
        );
    }

    #[test]
    fn command_line_quotes_words() {
        assert_eq!(
            command_line(&s(&[
                "--ua=a b",
                "--delay=5",
                "http://e.com/?a=1&b=2",
                "it's",
                ""
            ])),
            r"grab-site '--ua=a b' --delay=5 'http://e.com/?a=1&b=2' 'it'\''s' ''"
        );
    }

    #[test]
    fn controls_are_checked() {
        let c = Controls {
            ignores: Some("a\r\nb".into()),
            delay: Some(" 10-20 ".into()),
            concurrency: Some("4".into()),
        };
        assert_eq!(
            check_controls(&c).unwrap(),
            vec![
                ("delay", "10-20".to_string()),
                ("concurrency", "4".to_string()),
                ("ignores", "a\nb\n".to_string()),
            ]
        );
        for (delay, concurrency) in [(Some("5-1"), None), (None, Some("0")), (None, Some("x"))] {
            let c = Controls {
                ignores: None,
                delay: delay.map(String::from),
                concurrency: concurrency.map(String::from),
            };
            assert!(check_controls(&c).is_err());
        }
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn requests_need_our_host_origin_and_token() {
        let gui = Gui::new("tok".into(), 4000, "/w".into(), "/x".into());
        let ok = headers(&[("host", "127.0.0.1:4000"), (TOKEN_HEADER, "tok")]);
        assert!(gui.check(&ok, true).is_ok());
        let ok = headers(&[
            ("host", "localhost:4000"),
            ("origin", "http://localhost:4000"),
            (TOKEN_HEADER, "tok"),
        ]);
        assert!(gui.check(&ok, true).is_ok());
        assert!(
            gui.check(&headers(&[("host", "127.0.0.1:4000")]), false)
                .is_ok()
        );
        for bad in [
            headers(&[("host", "127.0.0.1:4000")]),
            headers(&[("host", "127.0.0.1:4000"), (TOKEN_HEADER, "tok2")]),
            headers(&[("host", "evil.example:4000"), (TOKEN_HEADER, "tok")]),
            headers(&[
                ("host", "127.0.0.1:4000"),
                ("origin", "http://evil.example"),
                (TOKEN_HEADER, "tok"),
            ]),
        ] {
            assert!(gui.check(&bad, true).is_err(), "{bad:?}");
        }
        assert!(
            gui.check(&headers(&[("host", "evil.example")]), false)
                .is_err()
        );
    }
}
