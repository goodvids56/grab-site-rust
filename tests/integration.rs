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
use axum::response::Response;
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

#[test]
fn bad_options_fail_before_creating_dir() {
    let work = tempfile::tempdir().unwrap();
    let port = free_port();
    let cases: &[&[&str]] = &[
        &["--igsets", "nonexistent", "--dir", "d", "http://e.com/"],
        &["--igsets", "../global", "--dir", "d", "http://e.com/"],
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
