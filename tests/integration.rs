//! End-to-end tests: run the real binaries against a local web site.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};

const GRAB_SITE: &str = env!("CARGO_BIN_EXE_grab-site");
const GS_SERVER: &str = env!("CARGO_BIN_EXE_gs-server");
const GS_DUMP_URLS: &str = env!("CARGO_BIN_EXE_gs-dump-urls");

type Hits = Arc<Mutex<HashMap<String, u32>>>;

fn html(body: &str) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "text/html")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn site(State(hits): State<Hits>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    *hits.lock().unwrap().entry(path.clone()).or_default() += 1;
    match path.as_str() {
        "/" => html(
            r#"<html><head><link rel="stylesheet" href="/style.css"></head><body>
            <a href="page2.html">two</a> <a href="missing.html">gone</a> <a href="redir">r</a>
            <a href="chunked">c</a> <a href="err500">e</a> <a href="gz.html">g</a> <a href="clip.mp4">v</a>
            <a href="/junk/1">junk</a> <img src="/img.png"></body></html>"#,
        ),
        "/style.css" => Response::builder()
            .header(header::CONTENT_TYPE, "text/css")
            .body(Body::from("body { background: url('bg.png') }"))
            .unwrap(),
        "/page2.html" => html("<html><body>second page <a href='/'>home</a></body></html>"),
        "/target.html" => html("<html><body>redirect target</body></html>"),
        "/redir" => Response::builder()
            .status(302)
            .header(header::LOCATION, "/target.html")
            .body(Body::empty())
            .unwrap(),
        "/chunked" => {
            let parts: Vec<Result<&'static str, std::io::Error>> = vec![
                Ok("<html><body>chunked "),
                Ok("page <a href='from-chunked.html'>x</a>"),
                Ok("</body></html>"),
            ];
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html")
                .body(Body::from_stream(futures_util::stream::iter(parts)))
                .unwrap()
        }
        "/gz.html" => {
            use std::io::Write;
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gz.write_all(b"<html><a href='from-gz.html'>x</a></html>")
                .unwrap();
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Body::from(gz.finish().unwrap()))
                .unwrap()
        }
        "/ignores.txt" => "# Comment\r\n^http://{any_start_netloc}/many/\r\n".into_response(),
        "/to-ignores" => Response::builder()
            .status(302)
            .header(header::LOCATION, "/ignores.txt")
            .body(Body::empty())
            .unwrap(),
        "/err500" => Response::builder()
            .status(500)
            .body(Body::from("oops"))
            .unwrap(),
        "/clip.mp4" => Response::builder()
            .header(header::CONTENT_TYPE, "video/mp4")
            .body(Body::from("VIDEO"))
            .unwrap(),
        p if p.starts_with("/many/") => {
            let n: u32 = p[6..].parse().unwrap_or(0);
            html(&format!(
                "<html><body>page {n} <a href='/many/{}'>next</a></body></html>",
                n + 1
            ))
        }
        "/img.png" | "/bg.png" | "/from-chunked.html" | "/from-gz.html" | "/junk/1" => html("ok"),
        _ => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("not found"))
            .unwrap(),
    }
}

/// Serve the test site on a random port in a background thread.
fn start_site(limit_many: u32) -> (String, Hits) {
    let hits: Hits = Arc::default();
    let h = hits.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            let app = axum::Router::new()
                .route(
                    "/many/{n}",
                    axum::routing::get(
                        move |axum::extract::Path(n): axum::extract::Path<u32>,
                              State(h): State<Hits>| async move {
                            *h.lock().unwrap().entry(format!("/many/{n}")).or_default() += 1;
                            let next = if n < limit_many {
                                format!("<a href='/many/{}'>next</a>", n + 1)
                            } else {
                                String::new()
                            };
                            html(&format!("<html><body>page {n} {next}</body></html>"))
                        },
                    ),
                )
                .fallback(site)
                .with_state(h);
            axum::serve(listener, app).await.unwrap();
        });
    });
    let addr = rx.recv().unwrap();
    (format!("http://{addr}/"), hits)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(bin: &str, args: &[&str], cwd: &Path, port: u16) -> Output {
    let out = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .env("GRAB_SITE_PORT", port.to_string())
        .env("GRAB_SITE_HOST", "127.0.0.1")
        .output()
        .unwrap();
    Output {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn dump(db: &Path, status: &str) -> Vec<String> {
    let out = Command::new(GS_DUMP_URLS)
        .arg(db)
        .arg(status)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

fn warc_text(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if name.ends_with(".warc.gz") && !name.contains("-meta.") {
            let mut s = Vec::new();
            flate2::read::MultiGzDecoder::new(std::fs::File::open(&p).unwrap())
                .read_to_end(&mut s)
                .unwrap();
            text.push_str(&String::from_utf8_lossy(&s));
        }
    }
    text
}

struct Server {
    child: std::process::Child,
    log: Arc<Mutex<String>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server(port: u16) -> Server {
    let mut child = Command::new(GS_SERVER)
        .env("GRAB_SITE_PORT", port.to_string())
        .env("GRAB_SITE_INTERFACE", "127.0.0.1")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let log = Arc::new(Mutex::new(String::new()));
    let mut stderr = child.stderr.take().unwrap();
    let l = log.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut buf) {
            if n == 0 {
                break;
            }
            l.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let server = Server { child, log };
    wait_for("gs-server to listen", || {
        server
            .log
            .lock()
            .unwrap()
            .contains(&format!("listening on 127.0.0.1:{port}"))
    });
    server
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Connect as a dashboard and collect every message received.
fn dashboard(port: u16) -> Arc<Mutex<Vec<serde_json::Value>>> {
    let msgs = Arc::new(Mutex::new(Vec::new()));
    let m = msgs.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let (mut ws, _) =
                tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/stream"))
                    .await
                    .unwrap();
            ws.send(tokio_tungstenite::tungstenite::Message::text(
                r#"{"type":"hello","mode":"dashboard","user_agent":"test"}"#,
            ))
            .await
            .unwrap();
            tx.send(()).unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                if let Ok(text) = msg.to_text() {
                    if let Ok(v) = serde_json::from_str(text) {
                        m.lock().unwrap().push(v);
                    }
                }
            }
        });
    });
    rx.recv().unwrap();
    msgs
}

#[test]
fn crawl_end_to_end_with_dashboard() {
    let (site, hits) = start_site(0);
    let port = free_port();
    let server = start_server(port);
    let msgs = dashboard(port);
    wait_for("dashboard registration", || {
        server
            .log
            .lock()
            .unwrap()
            .contains("is dashboarding with test")
    });

    let work = tempfile::tempdir().unwrap();
    let ignores = work.path().join("my-ignores");
    std::fs::write(&ignores, "/junk/\n").unwrap();
    let out = run(
        GRAB_SITE,
        &[
            "--no-dupespotter",
            "--no-video",
            "--igon",
            "--import-ignores",
            ignores.to_str().unwrap(),
            "--dir",
            "crawl",
            &site,
        ],
        work.path(),
        port,
    );
    let dir = work.path().join("crawl");
    let all_output = format!("{}{}", out.stdout, out.stderr);
    assert_eq!(out.code, 8, "a 500 is a server error:\n{all_output}");
    assert!(out.stdout.contains("with exit code 8"), "{all_output}");
    assert!(
        all_output.contains(&format!("IGNOR {site}junk/1\n   by /junk/")),
        "{all_output}"
    );
    assert!(
        all_output.contains(&format!("IGNOR {site}clip.mp4\n   by [video]")),
        "{all_output}"
    );

    for f in [
        "id",
        "start_url",
        "igsets",
        "ignores",
        "wpull.db",
        "wpull.log",
        "cookies.txt",
        "warc_name",
    ] {
        assert!(dir.join(f).exists(), "missing {f}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("start_url")).unwrap(),
        site
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("skipped_videos")).unwrap(),
        format!("{site}clip.mp4\n")
    );

    let db = dir.join("wpull.db");
    let done = dump(&db, "done");
    for p in [
        "",
        "page2.html",
        "style.css",
        "bg.png",
        "img.png",
        "target.html",
        "chunked",
        "from-chunked.html",
        "gz.html",
        "from-gz.html",
        "clip.mp4",
    ] {
        assert!(
            done.contains(&format!("{site}{p}")),
            "{p:?} not done: {done:?}"
        );
    }
    assert!(dump(&db, "skipped").contains(&format!("{site}missing.html")));
    assert_eq!(dump(&db, "error"), vec![format!("{site}err500")]);
    assert!(dump(&db, "todo").is_empty());
    assert!(dump(&db, "in_progress").is_empty());

    let hits = hits.lock().unwrap();
    assert_eq!(hits.get("/err500"), Some(&3), "tried 3 times");
    assert_eq!(
        hits.get("/target.html"),
        Some(&1),
        "redirect target fetched once"
    );
    assert_eq!(hits.get("/page2.html"), Some(&1));
    assert_eq!(hits.get("/junk/1"), None, "ignored");

    let warc = warc_text(&dir);
    assert!(warc.contains("second page"));
    assert!(warc.contains(&format!("WARC-Target-URI: {site}page2.html\r\n")));
    assert!(warc.contains("WARC-Type: request"));
    // The raw chunked framing is kept in the WARC.
    assert!(
        warc.contains("Transfer-Encoding: chunked") || warc.contains("transfer-encoding: chunked")
    );
    assert!(
        warc.contains("\r\n14\r\n<html><body>chunked \r\n"),
        "chunk framing missing"
    );
    assert!(
        !warc.contains("VIDEO"),
        "skipped video body must not be downloaded"
    );
    let cdx = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.path().extension().is_some_and(|x| x == "cdx"));
    assert!(cdx.is_some(), "no .cdx");

    wait_for("final dashboard messages", || {
        msgs.lock().unwrap().iter().any(|m| {
            m["message"]
                .as_str()
                .is_some_and(|s| s.contains("Finished grab"))
        })
    });
    let msgs = msgs.lock().unwrap();
    // The startup line is logged as soon as the crawl starts. It must reach
    // the dashboard as a stdout event, so the dashboard has to be installed
    // before it is logged (upstream grab-site had this order wrong).
    let ident = std::fs::read_to_string(dir.join("id")).unwrap();
    let ident = ident.trim();
    let starting = msgs
        .iter()
        .find(|m| {
            m["message"]
                .as_str()
                .is_some_and(|s| s.starts_with("Starting crawl "))
        })
        .expect("startup line on the dashboard");
    assert_eq!(starting["type"], "stdout");
    assert_eq!(
        starting["message"],
        format!("Starting crawl {ident} of {site}\n")
    );
    assert_eq!(starting["job_data"]["ident"], ident);
    assert!(
        !msgs.iter().any(|m| m["type"] == "stderr"
            && m["message"]
                .as_str()
                .is_some_and(|s| s.contains("Starting crawl"))),
        "startup line must not be reported as an error"
    );
    let download = msgs
        .iter()
        .find(|m| m["type"] == "download" && m["url"] == format!("{site}page2.html"))
        .expect("download event for page2");
    assert_eq!(download["response_code"], 200);
    assert_eq!(download["wget_code"], "OK");
    assert!(download["job_data"]["started_at"].as_f64().unwrap() > 0.0);
    assert!(
        msgs.iter()
            .any(|m| m["type"] == "ignore" && m["pattern"] == "/junk/")
    );
    assert!(
        server
            .log
            .lock()
            .unwrap()
            .contains(&format!("is grabbing {site}"))
    );
}

#[test]
fn stop_file_then_resume_finishes_the_crawl() {
    let (site, hits) = start_site(30);
    let work = tempfile::tempdir().unwrap();
    let port = free_port();
    let start = format!("{site}many/0");
    let dir = work.path().join("crawl");
    let dir_s = dir.to_str().unwrap().to_string();

    // Stop the crawl partway with DIR/stop, as ctrl-c does.
    let mut child = Command::new(GRAB_SITE)
        .args([
            "--concurrency=1",
            "--delay=50",
            "--no-sitemaps",
            "--dir",
            &dir_s,
            &start,
        ])
        .current_dir(work.path())
        .env("GRAB_SITE_PORT", port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("some progress", || hits.lock().unwrap().len() >= 5);
    std::fs::write(dir.join("stop"), "").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let done_before = dump(&dir.join("wpull.db"), "done").len();
    assert!(done_before < 31, "stopped early ({done_before} done)");

    let out = run(GRAB_SITE, &["--resume", "--dir", &dir_s], work.path(), port);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(out.stdout.contains("Resuming crawl"));
    assert!(!dir.join("stop").exists());
    let done = dump(&dir.join("wpull.db"), "done");
    assert_eq!(done.len(), 31, "{done:?}");
    for (path, n) in hits.lock().unwrap().iter() {
        assert_eq!(*n, 1, "{path} fetched {n} times");
    }
    let segments: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with("-00001.warc.gz"))
        .collect();
    assert_eq!(segments.len(), 1, "resume writes a new segment");
    // Changing settings on resume rewrites only those control files.
    assert_eq!(
        std::fs::read_to_string(dir.join("concurrency")).unwrap(),
        "1"
    );
}

/// The one ignore set a crawl directory has downloaded.
fn saved_igset(dir: &Path) -> PathBuf {
    let mut files = std::fs::read_dir(dir.join("igsets_from_urls")).unwrap();
    let path = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    path
}

#[test]
fn ignores_from_options_and_urls() {
    let (lists, list_hits) = start_site(0);
    let (site, hits) = start_site(30);
    let work = tempfile::tempdir().unwrap();
    let port = free_port();
    let dir = work.path().join("d");

    // Bad ones fail before DIR is created.
    for (path, error) in [
        ("missing.txt", "HTTP status 404"),
        ("page2.html", "it is a web page"),
    ] {
        let url = format!("--igsets=forums,{lists}{path}");
        let out = run(GRAB_SITE, &[&url, "--dir=d", &site], work.path(), port);
        assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
        assert!(out.stderr.contains(error), "{}", out.stderr);
        assert!(!dir.exists());
    }

    // Own ignores follow the imported ones.
    std::fs::write(work.path().join("mine"), "/a/").unwrap();
    let page = format!("{site}page2.html");
    let own = ["--import-ignores=mine", "--ignore=/b/", "--ignore", "-c"];
    let own = [&own[..], &["--no-global-igset", "--1", "--dir=own", &page]].concat();
    let out = run(GRAB_SITE, &own, work.path(), port);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stdout.contains("Using these 3 ignores:"),
        "{}",
        out.stdout
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("own/ignores")).unwrap(),
        "/a/\n/b/\n-c\n"
    );
    hits.lock().unwrap().clear();

    // Used together with a shipped one; the start URL is never ignored.
    let start = format!("{site}many/0");
    let igsets = format!("--igsets=forums,{lists}to-ignores");
    let args = ["--igon", "--no-sitemaps", "--dir=d", &igsets];
    let out = run(
        GRAB_SITE,
        &[&args[..], &[&start]].concat(),
        work.path(),
        port,
    );
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    let netloc = site.trim_start_matches("http://").trim_end_matches('/');
    let ignored = format!(
        "IGNOR {site}many/1\n   by ^http://{}/many/",
        netloc.replace('.', r"\.")
    );
    assert!(
        out.stdout.contains(&ignored),
        "{}{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(hits.lock().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(dir.join("igsets")).unwrap(),
        format!("global,forums,{lists}to-ignores")
    );
    assert!(
        std::fs::read_to_string(saved_igset(&dir))
            .unwrap()
            .contains("/many/")
    );

    // Resuming uses the copy, also when the option is repeated as the GUI does.
    let before = list_hits.lock().unwrap()["/ignores.txt"];
    let out = run(
        GRAB_SITE,
        &[&args[..], &["--resume"]].concat(),
        work.path(),
        port,
    );
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert_eq!(list_hits.lock().unwrap()["/ignores.txt"], before);
}

#[test]
fn igset_url_added_during_the_crawl() {
    let (lists, _) = start_site(0);
    let (site, hits) = start_site(1000);
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("d");
    let mut child = Command::new(GRAB_SITE)
        .args(["--concurrency=1", "--delay=50", "--no-sitemaps", "--dir=d"])
        .arg(format!("{site}many/0"))
        .current_dir(work.path())
        .env("GRAB_SITE_PORT", free_port().to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("some progress", || hits.lock().unwrap().len() >= 3);
    std::fs::write(dir.join("igsets"), format!("global,{lists}ignores.txt")).unwrap();
    // The next page is ignored, which leaves nothing to crawl.
    let mut status = None;
    wait_for("the crawl to end", || {
        status = child.try_wait().unwrap();
        status.is_some()
    });
    assert_eq!(status.unwrap().code(), Some(0));
    assert!(hits.lock().unwrap().len() < 900);
    assert!(saved_igset(&dir).is_file());
}

#[test]
fn bad_options_fail_before_creating_dir() {
    let work = tempfile::tempdir().unwrap();
    let port = free_port();
    let cases: &[&[&str]] = &[
        &["--igsets", "nonexistent", "--dir", "d", "http://e.com/"],
        &["--igsets", "../global", "--dir", "d", "http://e.com/"],
        &["--import-ignores", "none", "--dir", "d", "http://e.com/"],
        &["--dir", "d", "example.com"],
        &[
            "--dir",
            "d",
            "--permanent-error-status-codes",
            "abc",
            "http://e.com/",
        ],
        &["--dir", "d", "--wpull-args=--youtube-dl", "http://e.com/"],
        &["--dir", "d", "-i", "no-such-file"],
        &["--dir", "d"],
        &["--resume"],
        &["--resume", "--dir", "d"],
    ];
    for args in cases {
        let out = run(GRAB_SITE, args, work.path(), port);
        assert_eq!(out.code, 1, "{args:?}: {}{}", out.stdout, out.stderr);
        assert!(
            out.stderr.starts_with("ERROR: "),
            "{args:?}: {}",
            out.stderr
        );
        assert!(!work.path().join("d").exists(), "{args:?} created DIR");
    }
    let out = run(
        GRAB_SITE,
        &["--concurrency", "0", "http://e.com/"],
        work.path(),
        port,
    );
    assert_eq!(out.code, 2, "usage error");
    let bad_ignore = ["--ignore=(", "--dir=d", "http://e.com/"];
    let out = run(GRAB_SITE, &bad_ignore, work.path(), port);
    assert_eq!(out.code, 2, "usage error");
    let bad_port = Command::new(GRAB_SITE)
        .args(["--dir", "d", "http://e.com/"])
        .current_dir(work.path())
        .env("GRAB_SITE_PORT", "99999")
        .output()
        .unwrap();
    assert_eq!(bad_port.status.code(), Some(1));
    assert!(!work.path().join("d").exists());

    std::fs::create_dir(work.path().join("full")).unwrap();
    std::fs::write(work.path().join("full/x"), "").unwrap();
    let out = run(
        GRAB_SITE,
        &["--dir", "full", "http://e.com/"],
        work.path(),
        port,
    );
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("already exists and is not an empty directory")
    );
}

#[test]
fn input_file_crawl_with_one_level() {
    let (site, hits) = start_site(0);
    let work = tempfile::tempdir().unwrap();
    std::fs::write(
        work.path().join("urls"),
        format!("{site}page2.html\n\n{site}target.html\n"),
    )
    .unwrap();
    let out = run(
        GRAB_SITE,
        &["--1", "-i", "urls", "--dir", "c", "--id", "my-id"],
        work.path(),
        free_port(),
    );
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    let dir = work.path().join("c");
    assert_eq!(std::fs::read_to_string(dir.join("id")).unwrap(), "my-id");
    assert!(
        std::fs::read_to_string(dir.join("start_url"))
            .unwrap()
            .starts_with("file:///")
    );
    let mut done = dump(&dir.join("wpull.db"), "done");
    done.sort();
    assert_eq!(
        done,
        vec![format!("{site}page2.html"), format!("{site}target.html")]
    );
    assert_eq!(
        hits.lock().unwrap().get("/"),
        None,
        "--1 does not follow links"
    );
}

#[test]
fn dashboard_http() {
    let port = free_port();
    let _server = start_server(port);
    let get = |path: &str| -> (u16, String, Vec<u8>) {
        use std::io::Write;
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).unwrap();
        let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&buf[..split]).to_string();
        let code = head[9..12].parse().unwrap();
        (code, head.to_ascii_lowercase(), buf[split + 4..].to_vec())
    };
    let (code, head, body) = get("/?x=1");
    assert_eq!(code, 200);
    assert!(head.contains("content-type: text/html; charset=utf-8"));
    assert!(head.contains("x-frame-options: deny"));
    assert!(head.contains("cache-control: no-cache"));
    assert!(String::from_utf8_lossy(&body).contains("<html"));
    assert_eq!(get("/favicon.ico").0, 200);
    assert_eq!(get("/dashboard/app.js").0, 200);
    let (code, _, body) = get("/nope");
    assert_eq!(code, 404);
    assert!(String::from_utf8_lossy(&body).contains("404 Not Found"));
}

#[test]
fn server_exits_when_port_is_busy() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let out = Command::new(GS_SERVER)
        .env("GRAB_SITE_PORT", port.to_string())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Cannot listen on"));
}

const GS_IA_UPLOAD: &str = env!("CARGO_BIN_EXE_gs-ia-upload");

#[derive(Clone, Debug)]
struct IaPut {
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

type IaPuts = Arc<Mutex<Vec<IaPut>>>;

/// A fake archive.org: S3 PUTs are recorded, and POST /login accepts
/// me@example.com / hunter2 and returns the keys LOGINAK / LOGINSK.
fn start_fake_ia() -> (String, IaPuts) {
    let puts: IaPuts = Arc::default();
    let p = puts.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            let app = axum::Router::new()
                .fallback(|State(puts): State<IaPuts>, req: Request| async move {
                    let method = req.method().clone();
                    let path = req.uri().path().to_string();
                    let headers = req
                        .headers()
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
                        .collect();
                    let body = axum::body::to_bytes(req.into_body(), usize::MAX)
                        .await
                        .unwrap()
                        .to_vec();
                    if method == "POST" && path == "/login" {
                        let form = String::from_utf8_lossy(&body);
                        let json = if form.contains("email=me%40example.com")
                            && form.contains("password=hunter2")
                        {
                            r#"{"success":true,"values":{"s3":{"access":"LOGINAK","secret":"LOGINSK"}}}"#
                        } else {
                            r#"{"success":false,"values":{"reason":"account_bad_password"}}"#
                        };
                        return Response::new(Body::from(json));
                    }
                    puts.lock().unwrap().push(IaPut {
                        path,
                        headers,
                        body,
                    });
                    Response::new(Body::empty())
                })
                .with_state(p);
            axum::serve(listener, app).await.unwrap();
        });
    });
    (format!("http://{}", rx.recv().unwrap()), puts)
}

/// A command with no archive.org settings from the person running the tests.
fn ia_command(bin: &str, home: &Path, ia: &str) -> Command {
    let mut c = Command::new(bin);
    for var in [
        "IA_ACCESS_KEY",
        "IA_SECRET_KEY",
        "IA_EMAIL",
        "IA_PASSWORD",
        "IA_CONFIG_FILE",
        "XDG_CONFIG_HOME",
    ] {
        c.env_remove(var);
    }
    c.env("HOME", home)
        .env("USERPROFILE", home)
        .env("GRAB_SITE_IA_S3_URL", ia)
        .env("GRAB_SITE_IA_LOGIN_URL", format!("{ia}/login"));
    c
}

fn gunzip(data: &[u8]) -> String {
    let mut s = Vec::new();
    flate2::read::MultiGzDecoder::new(data)
        .read_to_end(&mut s)
        .unwrap();
    String::from_utf8_lossy(&s).into_owned()
}

#[test]
fn crawl_uploads_to_archive_org() {
    let (site, _hits) = start_site(0);
    let (ia, puts) = start_fake_ia();
    let work = tempfile::tempdir().unwrap();
    let finished = work.path().join("finished");
    std::fs::create_dir(&finished).unwrap();
    let port = free_port();
    let out = ia_command(GRAB_SITE, work.path(), &ia)
        // Log in with an email address and password.
        .env("IA_EMAIL", "me@example.com")
        .env("IA_PASSWORD", "hunter2")
        .env("GRAB_SITE_PORT", port.to_string())
        .current_dir(work.path())
        .args([
            "--dir",
            "crawl",
            "--no-sitemaps",
            "--warc-max-size=1",
            "--finished-warc-dir",
            finished.to_str().unwrap(),
            "--upload-to-ia",
            "--ia-item",
            "test crawl_{domain}_{id8}",
            "--ia-collection=test_collection",
            "--ia-title=Crawl of {domain}",
            "--ia-subject=one",
            "--ia-subject=two",
            "--ia-meta=language:eng",
            "--ia-delete-after-upload",
            "--id=0123456789abcdef",
            &site,
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The test site has a 404 and a 500, so wpull's exit code is 8.
    assert_eq!(out.status.code(), Some(8), "{stdout}{stderr}");
    assert!(stdout.contains("All uploads finished"), "{stdout}{stderr}");

    let puts = puts.lock().unwrap().clone();
    let names: Vec<&str> = puts
        .iter()
        .map(|p| p.path.rsplit('/').next().unwrap())
        .collect();
    let item = "test-crawl_127.0.0.1_01234567";
    for p in &puts {
        assert!(p.path.starts_with(&format!("/{item}/")), "{}", p.path);
        assert_eq!(p.headers["authorization"], "LOW LOGINAK:LOGINSK");
        assert_eq!(p.headers["content-length"], p.body.len().to_string());
        assert_eq!(p.headers["x-archive-meta-collection"], "test_collection");
        assert_eq!(p.headers["x-archive-meta-title"], "Crawl of 127.0.0.1");
        assert_eq!(p.headers["x-archive-meta01-subject"], "one");
        assert_eq!(p.headers["x-archive-meta02-subject"], "two");
        assert_eq!(p.headers["x-archive-meta-language"], "eng");
        assert_eq!(p.headers["x-archive-meta-mediatype"], "web");
    }
    // Several segments (--warc-max-size=1), then the meta WARC, then the CDX,
    // which alone asks for a derive.
    let n = names.len();
    assert!(n >= 4, "{names:?}");
    assert!(names[..n - 2].iter().all(|n| n.ends_with(".warc.gz")));
    assert!(names[n - 2].ends_with("-meta.warc.gz"), "{names:?}");
    assert!(names[n - 1].ends_with(".cdx"), "{names:?}");
    for p in &puts[..n - 1] {
        assert_eq!(p.headers["x-archive-queue-derive"], "0");
    }
    assert_eq!(puts[n - 1].headers["x-archive-queue-derive"], "1");

    let warcs: String = puts[..n - 2].iter().map(|p| gunzip(&p.body)).collect();
    assert!(
        warcs.contains("second page"),
        "the crawl's WARCs were uploaded"
    );
    assert!(
        !warcs.contains("hunter2"),
        "the password is not in the WARCs"
    );
    assert!(gunzip(&puts[n - 2].body).contains("urn:X-grab-site:log"));

    assert_eq!(
        std::fs::read_to_string(work.path().join("crawl/ia_item")).unwrap(),
        format!("{item}\n")
    );
    assert!(!puts[0].headers.contains_key("x-archive-meta03-subject"));
    assert_eq!(
        puts[0].headers["x-archive-meta-scanner"],
        format!(
            "https://github.com/goodvids56/grab-site-rust (grab site rust) {}",
            env!("CARGO_PKG_VERSION")
        )
    );
    // Uploaded files were deleted and recorded.
    assert_eq!(std::fs::read_dir(&finished).unwrap().count(), 0);
    let recorded = std::fs::read_to_string(work.path().join("crawl/ia_uploaded")).unwrap();
    assert_eq!(recorded.lines().collect::<Vec<_>>(), names);
}

#[test]
fn archive_org_option_errors_fail_before_creating_dir() {
    let (ia, puts) = start_fake_ia();
    let work = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], &str)] = &[
        (&["--ia-title=x"], "only with --upload-to-ia"),
        (&["--upload-to-ia"], "no archive.org credentials"),
        (
            &["--upload-to-ia", "--ia-item={nope}"],
            "unknown placeholder",
        ),
        (
            &["--upload-to-ia", "--ia-config=missing.ini"],
            "missing.ini",
        ),
    ];
    for (args, message) in cases {
        let out = ia_command(GRAB_SITE, work.path(), &ia)
            .current_dir(work.path())
            .args(["--dir", "d"])
            .args(*args)
            .arg("http://e.com/")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        assert!(!work.path().join("d").exists(), "{args:?} created DIR");
    }
    let out = ia_command(GRAB_SITE, work.path(), &ia)
        .current_dir(work.path())
        .env("IA_EMAIL", "me@example.com")
        .env("IA_PASSWORD", "wrong")
        .args(["--dir", "d", "--upload-to-ia", "http://e.com/"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("wrong password"));
    assert!(!work.path().join("d").exists());
    assert!(puts.lock().unwrap().is_empty());
}

#[test]
fn gs_ia_upload_login_then_upload() {
    let (ia, puts) = start_fake_ia();
    let home = tempfile::tempdir().unwrap();
    let out = ia_command(GS_IA_UPLOAD, home.path(), &ia)
        .env("IA_EMAIL", "me@example.com")
        .env("IA_PASSWORD", "hunter2")
        .arg("login")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let config = home.path().join(".config/internetarchive/ia.ini");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains("[s3]") && text.contains("access = LOGINAK"),
        "{text}"
    );

    let a = home.path().join("a.warc.gz");
    let b = home.path().join("b.cdx");
    std::fs::write(&a, "aaa").unwrap();
    std::fs::write(&b, "bbb").unwrap();
    let upload = |env_keys: bool| {
        let mut c = ia_command(GS_IA_UPLOAD, home.path(), &ia);
        if env_keys {
            c.env("IA_ACCESS_KEY", "ENVAK")
                .env("IA_SECRET_KEY", "ENVSK");
        }
        c.args(["upload", "--ia-item=my-item", "--ia-meta=title:My files"]);
        if env_keys {
            c.arg("--no-ia-derive");
        }
        let out = c.arg(&a).arg(&b).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    upload(false);
    upload(true);
    let puts = puts.lock().unwrap().clone();
    assert_eq!(puts.len(), 4);
    let paths: Vec<&str> = puts.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/my-item/a.warc.gz",
            "/my-item/b.cdx",
            "/my-item/a.warc.gz",
            "/my-item/b.cdx"
        ]
    );
    assert_eq!(puts[0].headers["authorization"], "LOW LOGINAK:LOGINSK");
    assert_eq!(puts[2].headers["authorization"], "LOW ENVAK:ENVSK");
    assert_eq!(puts[0].body, b"aaa");
    assert_eq!(puts[0].headers["x-archive-meta-title"], "My files");
    // Derived after the last file by default; never with --no-ia-derive.
    assert_eq!(puts[0].headers["x-archive-queue-derive"], "0");
    assert_eq!(puts[1].headers["x-archive-queue-derive"], "1");
    assert_eq!(puts[2].headers["x-archive-queue-derive"], "0");
    assert_eq!(puts[3].headers["x-archive-queue-derive"], "0");
    assert!(a.exists(), "kept without --ia-delete-after-upload");
}

/// Without a terminal, as in the Android app's command line, the password is
/// read from stdin.
#[cfg(target_os = "linux")]
#[test]
fn gs_ia_upload_login_without_a_terminal() {
    use std::io::Write;
    let (ia, _) = start_fake_ia();
    let home = tempfile::tempdir().unwrap();
    let mut child = ia_command("setsid", home.path(), &ia)
        .args(["--wait", GS_IA_UPLOAD, "login"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"me@example.com\nhunter2\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("archive.org password: "), "{stderr}");
    let config = home.path().join(".config/internetarchive/ia.ini");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("access = LOGINAK"), "{text}");
}

#[test]
fn resume_uploads_segments_of_the_interrupted_run() {
    let (site, hits) = start_site(30);
    let (ia, puts) = start_fake_ia();
    let puts_handle = puts.clone();
    let work = tempfile::tempdir().unwrap();
    let port = free_port();
    let dir = work.path().join("crawl");
    let start = format!("{site}many/0");
    let mut child = ia_command(GRAB_SITE, work.path(), &ia)
        .env("GRAB_SITE_PORT", port.to_string())
        .current_dir(work.path())
        .args([
            "--concurrency=1",
            "--delay=50",
            "--no-sitemaps",
            "--warc-max-size=1",
            "--dir=crawl",
            &start,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("some progress", || hits.lock().unwrap().len() >= 5);
    std::fs::write(dir.join("stop"), "").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let mut before: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".warc.gz") && !n.contains("-meta."))
        .collect();
    before.sort();
    assert!(before.len() >= 2, "{before:?}");

    let out = ia_command(GRAB_SITE, work.path(), &ia)
        .env("GRAB_SITE_PORT", port.to_string())
        .env("IA_ACCESS_KEY", "AK")
        .env("IA_SECRET_KEY", "SK")
        .current_dir(work.path())
        .args([
            "--resume",
            "--dir=crawl",
            "--warc-max-size=1",
            "--upload-to-ia",
            "--ia-files=warc",
            "--ia-upload-at-end",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(
        stdout.contains("was not uploaded by the interrupted run"),
        "{stdout}"
    );
    let puts = puts.lock().unwrap().clone();
    // The default item: webcrawl-{domain}-{datetime}, remembered in DIR.
    let item = std::fs::read_to_string(dir.join("ia_item")).unwrap();
    let item = item.trim();
    let datetime = item.strip_prefix("webcrawl-127.0.0.1-").unwrap_or("");
    assert!(
        datetime.len() == 14 && datetime.bytes().all(|b| b.is_ascii_digit()),
        "{item}"
    );
    let (d, t) = (&datetime[..8], &datetime[8..]);
    let date = format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..]);
    let time = format!("{}:{}:{}", &t[..2], &t[2..4], &t[4..]);
    let h = &puts[0].headers;
    assert_eq!(h["x-archive-meta-collection"], "opensource_media");
    assert_eq!(
        h["x-archive-meta-title"],
        format!("Web Crawl 127.0.0.1 {date} {time}")
    );
    assert_eq!(
        h["x-archive-meta-description"],
        format!("Web crawl of {start} on {date} {time}")
    );
    assert_eq!(h["x-archive-meta01-subject"], "Web Crawl");
    assert_eq!(h["x-archive-meta02-subject"], "127.0.0.1");
    assert_eq!(
        h["x-archive-meta-scanner"],
        format!(
            "https://github.com/goodvids56/grab-site-rust (grab site rust) {}",
            env!("CARGO_PKG_VERSION")
        )
    );
    assert_eq!(h["x-archive-meta-date"], date);
    let names: Vec<String> = puts
        .iter()
        .map(|p| {
            p.path
                .strip_prefix(&format!("/{item}/"))
                .unwrap()
                .to_string()
        })
        .collect();
    // The earlier segments come first, then this run's; only WARCs (--ia-files).
    assert_eq!(names[..before.len()], before[..], "{names:?}");
    assert!(names.len() > before.len());
    assert!(
        names
            .iter()
            .all(|n| n.ends_with(".warc.gz") && !n.contains("-meta."))
    );
    let mut unique = names.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "{names:?}");

    // Resuming again keeps uploading into the item remembered in DIR/ia_item.
    std::fs::write(dir.join("ia_item"), "remembered-item\n").unwrap();
    let before = puts.len();
    let out = ia_command(GRAB_SITE, work.path(), &ia)
        .env("GRAB_SITE_PORT", port.to_string())
        .env("IA_ACCESS_KEY", "AK")
        .env("IA_SECRET_KEY", "SK")
        .current_dir(work.path())
        .args(["--resume", "--dir=crawl", "--upload-to-ia"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let puts = puts_handle.lock().unwrap().clone();
    assert!(puts.len() > before);
    assert!(
        puts[before..]
            .iter()
            .all(|p| p.path.starts_with("/remembered-item/"))
    );
}

/// A running `grab-site --gui`, killed when dropped.
struct GuiProcess {
    child: std::process::Child,
    base: String,
    token: String,
    rt: tokio::runtime::Runtime,
}

impl Drop for GuiProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl GuiProcess {
    fn start(cwd: &Path, dashboard_port: u16) -> GuiProcess {
        GuiProcess::start_with(Command::new(GRAB_SITE), cwd, dashboard_port)
    }

    fn start_with(mut command: Command, cwd: &Path, dashboard_port: u16) -> GuiProcess {
        let mut child = command
            .args(["--gui", "--no-browser"])
            .current_dir(cwd)
            .env("GRAB_SITE_PORT", dashboard_port.to_string())
            .env("GRAB_SITE_HOST", "127.0.0.1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut first = String::new();
        std::io::BufRead::read_line(&mut stdout, &mut first).unwrap();
        // Keep reading, so the GUI never blocks on a full pipe.
        std::thread::spawn(move || std::io::copy(&mut stdout, &mut std::io::sink()));
        let url = first
            .trim()
            .strip_prefix("grab-site GUI: ")
            .unwrap_or_else(|| panic!("unexpected first line {first:?}"));
        let (base, token) = url.split_once("/#token=").unwrap();
        GuiProcess {
            child,
            base: base.to_string(),
            token: token.to_string(),
            rt: tokio::runtime::Runtime::new().unwrap(),
        }
    }

    /// Call the API; returns the status and the JSON body.
    fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value) {
        self.rt.block_on(async {
            let client = reqwest::Client::new();
            let mut req = client.request(method.parse().unwrap(), format!("{}{path}", self.base));
            if let Some(t) = token {
                req = req.header("X-Grab-Site-Token", t);
            }
            if let Some(b) = body {
                req = req.json(&b);
            }
            let res = req.send().await.unwrap();
            let status = res.status().as_u16();
            let text = res.text().await.unwrap();
            (
                status,
                serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
            )
        })
    }

    fn api(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> serde_json::Value {
        let (status, value) = self.call(method, path, Some(&self.token.clone()), body);
        assert_eq!(status, 200, "{method} {path}: {value}");
        value
    }

    fn job(&self, n: u64) -> serde_json::Value {
        self.api("GET", "/api/jobs", None)["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["n"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("no job {n}"))
    }

    fn wait_until_ended(&self, n: u64) -> serde_json::Value {
        let mut job = serde_json::Value::Null;
        wait_for(&format!("crawl {n} to end"), || {
            job = self.job(n);
            !matches!(job["state"].as_str(), Some("running" | "stopping"))
        });
        job
    }

    fn log_text(&self, n: u64) -> String {
        self.api("GET", &format!("/api/jobs/{n}/log"), None)["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l[2].as_str().unwrap().to_string() + "\n")
            .collect()
    }
}

#[test]
fn gui_starts_stops_and_resumes_crawls() {
    let (site, hits) = start_site(30);
    let work = tempfile::tempdir().unwrap();
    let gui = GuiProcess::start(work.path(), free_port());

    // The page is public; the API needs the token.
    let (status, page) = gui.call("GET", "/", None, None);
    assert_eq!(status, 200);
    assert!(page.as_str().unwrap().contains("New crawl"));
    assert_eq!(gui.call("GET", "/api/jobs", None, None).0, 403);
    assert_eq!(gui.call("GET", "/api/jobs", Some("wrong"), None).0, 403);
    let info = gui.api("GET", "/api/info", None);
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        info["ignore_sets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "forums")
    );

    // A bad command line is refused before anything starts.
    let (status, err) = gui.call(
        "POST",
        "/api/start",
        Some(&gui.token.clone()),
        Some(serde_json::json!({"options": ["--concurrency=0"], "urls": [site]})),
    );
    assert_eq!(status, 400, "{err}");

    // A crawl in the directory grab-site would choose.
    let n = gui.api(
        "POST",
        "/api/start",
        Some(serde_json::json!({
            "options": ["--1", "--no-sitemaps"],
            "urls": [format!("{site}page2.html")],
            "extra": "--no-video",
        })),
    )["n"]
        .as_u64()
        .unwrap();
    let job = gui.wait_until_ended(n);
    assert_eq!(job["state"], "finished", "{}", gui.log_text(n));
    let dir = PathBuf::from(job["dir"].as_str().unwrap());
    // Compare real paths: on macOS the temporary directory is behind a symlink.
    let real = |p: &Path| std::fs::canonicalize(p).unwrap();
    assert!(real(&dir).starts_with(real(work.path())), "{dir:?}");
    assert!(warc_text(&dir).contains("second page"));
    assert!(gui.log_text(n).contains("Finished grab"));
    let command = job["command"].as_str().unwrap();
    assert!(
        command.contains("--no-video") && command.contains("--id="),
        "{command}"
    );

    // Control files can be changed; bad values are refused.
    gui.api(
        "POST",
        &format!("/api/jobs/{n}/controls"),
        Some(serde_json::json!({"delay": "5-10", "ignores": "foo\nbar"})),
    );
    assert_eq!(std::fs::read_to_string(dir.join("delay")).unwrap(), "5-10");
    assert_eq!(
        std::fs::read_to_string(dir.join("ignores")).unwrap(),
        "foo\nbar\n"
    );
    assert_eq!(
        gui.api("GET", &format!("/api/jobs/{n}/controls"), None)["delay"],
        "5-10"
    );
    let (status, _) = gui.call(
        "POST",
        &format!("/api/jobs/{n}/controls"),
        Some(&gui.token.clone()),
        Some(serde_json::json!({"concurrency": "0"})),
    );
    assert_eq!(status, 400);
    gui.api("POST", &format!("/api/jobs/{n}/dismiss"), None);
    assert!(
        gui.api("GET", "/api/jobs", None)["jobs"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Stop a crawl partway, then resume it from the page.
    let n = gui.api(
        "POST",
        "/api/start",
        Some(serde_json::json!({
            "options": [
                "--concurrency=1",
                "--delay=50",
                "--no-sitemaps",
                "--dir=many",
                "--ignore=/first/",
                "--ignore=/second/",
            ],
            "urls": [format!("{site}many/0")],
        })),
    )["n"]
        .as_u64()
        .unwrap();
    wait_for("some progress", || {
        hits.lock()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with("/many/"))
            .count()
            >= 5
    });
    gui.api("POST", &format!("/api/jobs/{n}/stop"), None);
    let job = gui.wait_until_ended(n);
    assert_eq!(job["state"], "finished", "{}", gui.log_text(n));
    let dir = work.path().join("many");
    assert!(dump(&dir.join("wpull.db"), "done").len() < 31);
    let ignores = || std::fs::read_to_string(dir.join("ignores")).unwrap();
    assert_eq!(ignores(), "/first/\n/second/\n");
    gui.api(
        "POST",
        &format!("/api/jobs/{n}/controls"),
        Some(serde_json::json!({"ignores": "/changed/", "delay": "20", "concurrency": "3"})),
    );

    let resumed = gui.api("POST", &format!("/api/jobs/{n}/resume"), None)["n"]
        .as_u64()
        .unwrap();
    let job = gui.wait_until_ended(resumed);
    assert_eq!(job["state"], "finished", "{}", gui.log_text(resumed));
    assert!(job["command"].as_str().unwrap().contains("--resume"));
    assert!(gui.log_text(resumed).contains("Resuming crawl"));
    assert_eq!(dump(&dir.join("wpull.db"), "done").len(), 31);
    // Resuming keeps the changes.
    assert_eq!(ignores(), "/changed/\n");
    assert_eq!(std::fs::read_to_string(dir.join("delay")).unwrap(), "20");
    assert_eq!(
        std::fs::read_to_string(dir.join("concurrency")).unwrap(),
        "3"
    );
}

/// The names of the files PUT to the fake archive.org.
fn put_names(puts: &IaPuts) -> Vec<String> {
    puts.lock()
        .unwrap()
        .iter()
        .map(|p| p.path.rsplit('/').next().unwrap().to_string())
        .collect()
}

#[test]
fn upload_only_uploads_what_was_not_uploaded() {
    let (site, _hits) = start_site(0);
    let (ia, puts) = start_fake_ia();
    let work = tempfile::tempdir().unwrap();
    let out = run(
        GRAB_SITE,
        &[
            "--dir=c",
            "--id=feedface",
            "--no-sitemaps",
            "--warc-max-size=1",
            &site,
        ],
        work.path(),
        free_port(),
    );
    assert_eq!(out.code, 8, "{}{}", out.stdout, out.stderr);
    let dir = work.path().join("c");
    let warc_name = std::fs::read_to_string(dir.join("warc_name")).unwrap();
    let first = format!("{}-00000.warc.gz", warc_name.trim());
    // As if an earlier upload had sent the first segment.
    std::fs::write(dir.join("ia_uploaded"), format!("{first}\n")).unwrap();

    let upload = || {
        ia_command(GRAB_SITE, work.path(), &ia)
            .env("IA_ACCESS_KEY", "AK")
            .env("IA_SECRET_KEY", "SK")
            .current_dir(work.path())
            .args([
                "--upload-only",
                "--dir=c",
                "--ia-item=up-{id8}",
                "--ia-delete-after-upload",
            ])
            .output()
            .unwrap()
    };
    let out = upload();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = put_names(&puts);
    let n = names.len();
    assert!(n >= 3 && !names.contains(&first), "{names:?}");
    assert!(names[..n - 2].iter().all(|n| n.ends_with(".warc.gz")));
    assert!(names[n - 2].ends_with("-meta.warc.gz"), "{names:?}");
    assert!(names[n - 1].ends_with(".cdx"), "{names:?}");
    let all = puts.lock().unwrap().clone();
    for p in &all {
        assert!(p.path.starts_with("/up-feedface/"), "{}", p.path);
        assert_eq!(p.headers["authorization"], "LOW AK:SK");
        // The defaults name the crawl, as with --upload-to-ia.
        assert!(p.headers["x-archive-meta-title"].starts_with("Web Crawl 127.0.0.1 "));
        assert!(
            p.headers["x-archive-meta-description"].starts_with(&format!("Web crawl of {site}"))
        );
    }
    assert_eq!(all[n - 1].headers["x-archive-queue-derive"], "1");
    assert_eq!(
        std::fs::read_to_string(dir.join("ia_item")).unwrap(),
        "up-feedface\n"
    );
    let recorded = std::fs::read_to_string(dir.join("ia_uploaded")).unwrap();
    assert_eq!(recorded.lines().count(), n + 1);
    // Each uploaded file was deleted; the one uploaded before, and the rest of
    // the crawl directory, are kept.
    for name in &names {
        assert!(!dir.join(name).exists(), "{name} was not deleted");
    }
    assert!(dir.join(&first).exists());
    assert!(dir.join("wpull.db").exists() && dir.join("id").exists());

    // Everything is uploaded now.
    let out = upload();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Nothing to upload"));
    assert_eq!(puts.lock().unwrap().len(), n);

    // An interrupted crawl must be resumed first.
    std::fs::write(
        dir.join(format!("{}-00009.warc.gz-wpullinc", warc_name.trim())),
        "0",
    )
    .unwrap();
    let out = upload();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unfinished WARC"));
}

#[test]
fn gui_logs_in_to_archive_org_and_uploads_a_finished_crawl() {
    let (site, _hits) = start_site(0);
    let (ia, puts) = start_fake_ia();
    let work = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let gui = GuiProcess::start_with(
        ia_command(GRAB_SITE, home.path(), &ia),
        work.path(),
        free_port(),
    );

    let status = gui.api("GET", "/api/ia", None);
    assert!(status["source"].is_null(), "{status}");
    let (code, err) = gui.call(
        "POST",
        "/api/ia/login",
        Some(&gui.token.clone()),
        Some(serde_json::json!({"email": "me@example.com", "password": "wrong"})),
    );
    assert_eq!(code, 400);
    assert!(
        err["error"].as_str().unwrap().contains("wrong password"),
        "{err}"
    );
    let status = gui.api(
        "POST",
        "/api/ia/login",
        Some(serde_json::json!({"email": "me@example.com", "password": "hunter2"})),
    );
    let saved = status["source"].as_str().unwrap().to_string();
    assert!(
        std::fs::read_to_string(&saved)
            .unwrap()
            .contains("access = LOGINAK")
    );

    let n = gui.api(
        "POST",
        "/api/start",
        Some(serde_json::json!({
            "options": ["--1", "--no-sitemaps", "--dir=c"],
            "urls": [format!("{site}page2.html")],
        })),
    )["n"]
        .as_u64()
        .unwrap();
    assert_eq!(
        gui.wait_until_ended(n)["state"],
        "finished",
        "{}",
        gui.log_text(n)
    );

    // Only --ia-* options are accepted for an upload.
    let (code, _) = gui.call(
        "POST",
        &format!("/api/jobs/{n}/upload"),
        Some(&gui.token.clone()),
        Some(serde_json::json!({"options": ["--delay=5"]})),
    );
    assert_eq!(code, 400);
    let up = gui.api(
        "POST",
        &format!("/api/jobs/{n}/upload"),
        Some(serde_json::json!({
            "options": ["--ia-item=gui-test", "--ia-files=warc,cdx", "--ia-delete-after-upload"],
        })),
    )["n"]
        .as_u64()
        .unwrap();
    let job = gui.wait_until_ended(up);
    assert_eq!(job["state"], "finished", "{}", gui.log_text(up));
    assert_eq!(job["kind"], "upload");
    assert!(gui.log_text(up).contains("Done: "), "{}", gui.log_text(up));
    let names = put_names(&puts);
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names[0].ends_with("-00000.warc.gz") && names[1].ends_with(".cdx"));
    for p in puts.lock().unwrap().iter() {
        assert!(p.path.starts_with("/gui-test/"), "{}", p.path);
        assert_eq!(p.headers["authorization"], "LOW LOGINAK:LOGINSK");
    }
    // Upload and delete: the uploaded files are gone, the meta WARC (not
    // chosen for upload) is kept.
    let dir = work.path().join("c");
    for name in &names {
        assert!(!dir.join(name).exists(), "{name} was not deleted");
    }
    let left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        left.iter().any(|n| n.ends_with("-meta.warc.gz")),
        "{left:?}"
    );
}
