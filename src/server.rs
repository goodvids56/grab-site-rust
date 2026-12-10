//! gs-server: serves the dashboard and relays events from grab-site
//! processes ("grabbers") to every connected dashboard.
//!
//! Both run on the same port: a WebSocket upgrade on any path is a grabber or
//! dashboard connection; any other HTTP request gets a dashboard file.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use axum::body::Body;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::assets;

/// Bytes a dashboard may have queued before we stop sending it messages. A
/// dashboard that cannot keep up would otherwise make us buffer without limit.
pub const MAX_DASHBOARD_BACKLOG: usize = 1 << 20;

/// Largest WebSocket message we accept. The server takes input from anyone who can reach the port.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Lines the dashboard uses to mark a crawl finished or failed. They are always
/// delivered, even to a dashboard over the backlog limit, or the crawl would
/// stay shown as running forever.
static FATAL_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^Finished grab \S+ \S+ with exit code |^CRITICAL (Sorry|Please report)|^ERROR Fatal exception|No space left on device|^Fatal Python error:|^thread '.*' panicked",
    )
    .unwrap()
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Grabber,
    Dashboard,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Send this to every dashboard.
    Forward(Value),
    /// Drop the message, logging this as a warning.
    Warn(String),
    /// Drop the message, logging this at debug level.
    Debug(String),
}

fn field_type_ok(value: Option<&Value>, kind: &str) -> bool {
    match (value, kind) {
        (Some(Value::String(_)), "str") => true,
        (Some(Value::Number(n)), "int") => n.is_i64() || n.is_u64(),
        (Some(Value::Number(_)), "number") => true,
        _ => false,
    }
}

/// The first of fields missing from obj or of the wrong type.
fn bad_field<'a>(obj: &Map<String, Value>, fields: &[(&'a str, &str)]) -> Option<&'a str> {
    fields
        .iter()
        .find(|(name, kind)| !field_type_ok(obj.get(*name), kind))
        .map(|(name, _)| *name)
}

/// Check a message from a grabber and build what dashboards receive.
pub fn check_grabber_message(peer: &str, obj: &Map<String, Value>) -> Verdict {
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let fields: &[(&str, &str)] = match kind {
        "download" => &[
            ("url", "str"),
            ("response_code", "int"),
            ("response_message", "str"),
        ],
        "stdout" | "stderr" => &[("message", "str")],
        "ignore" => &[("url", "str"), ("pattern", "str")],
        _ => {
            return Verdict::Debug(format!(
                "{peer} sent unknown type {:?}; ignoring it",
                obj.get("type")
            ));
        }
    };
    let Some(Value::Object(job_data)) = obj.get("job_data") else {
        return Verdict::Warn(format!("{peer} sent {kind} without job_data; ignoring it"));
    };
    if let Some(name) = bad_field(
        job_data,
        &[("ident", "str"), ("url", "str"), ("started_at", "number")],
    ) {
        return Verdict::Warn(format!(
            "{peer} sent job_data with bad or missing {name:?}; ignoring it"
        ));
    }
    // The dashboard turns started_at into a date, which fails for NaN or infinity.
    if !job_data["started_at"].as_f64().is_some_and(f64::is_finite) {
        return Verdict::Warn(format!(
            "{peer} sent job_data with a started_at that is not a finite number; ignoring it"
        ));
    }
    if let Some(name) = bad_field(obj, fields) {
        return Verdict::Warn(format!(
            "{peer} sent {kind} with bad or missing {name:?}; ignoring it"
        ));
    }
    let job_data = Value::Object(job_data.clone());
    Verdict::Forward(match kind {
        "download" => json!({
            "type": kind,
            "job_data": job_data,
            "url": obj["url"],
            "response_code": obj["response_code"],
            "wget_code": obj["response_message"],
        }),
        "stdout" | "stderr" => {
            json!({"type": kind, "job_data": job_data, "message": obj["message"]})
        }
        _ => {
            json!({"type": kind, "job_data": job_data, "url": obj["url"], "pattern": obj["pattern"]})
        }
    })
}

/// True for a message that must reach dashboards even when they are behind.
pub fn must_deliver(msg: &Value) -> bool {
    matches!(msg["type"].as_str(), Some("stdout" | "stderr"))
        && msg["message"]
            .as_str()
            .is_some_and(|m| FATAL_LINE_RE.is_match(m))
}

struct Client {
    peer: String,
    mode: Option<Mode>,
    tx: mpsc::UnboundedSender<Utf8Bytes>,
    /// Bytes handed to this client's writer but not yet written to its socket.
    backlog: Arc<AtomicUsize>,
    dropping: bool,
}

#[derive(Default)]
pub struct Hub {
    clients: Mutex<HashMap<u64, Client>>,
    next_id: AtomicU64,
}

impl Hub {
    fn broadcast(&self, msg: &Value) {
        // Encode once, then send the same bytes to every dashboard.
        let payload: Utf8Bytes = msg.to_string().into();
        let must = must_deliver(msg);
        let mut clients = self.clients.lock().unwrap();
        for client in clients.values_mut() {
            if client.mode != Some(Mode::Dashboard) {
                continue;
            }
            if !must && client.backlog.load(Ordering::Relaxed) > MAX_DASHBOARD_BACKLOG {
                if !client.dropping {
                    log::warn!(
                        "{} is not keeping up; dropping messages until it catches up",
                        client.peer
                    );
                }
                client.dropping = true;
                continue;
            }
            client.dropping = false;
            client.backlog.fetch_add(payload.len(), Ordering::Relaxed);
            let _ = client.tx.send(payload.clone());
        }
    }

    fn handle_text(&self, id: u64, peer: &str, text: &[u8]) {
        let obj = match std::str::from_utf8(text)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            Some(Value::Object(obj)) => obj,
            Some(_) => {
                log::warn!("{peer} sent a message that is not a JSON object; ignoring it");
                return;
            }
            None => {
                log::warn!("{peer} sent a message that is not valid JSON; ignoring it");
                return;
            }
        };
        let mode = self.clients.lock().unwrap().get(&id).and_then(|c| c.mode);
        match mode {
            None => self.handle_hello(id, peer, &obj),
            Some(Mode::Grabber) => match check_grabber_message(peer, &obj) {
                Verdict::Forward(msg) => self.broadcast(&msg),
                Verdict::Warn(w) => log::warn!("{w}"),
                Verdict::Debug(d) => log::debug!("{d}"),
            },
            Some(Mode::Dashboard) => {}
        }
    }

    fn handle_hello(&self, id: u64, peer: &str, obj: &Map<String, Value>) {
        if obj.get("type").and_then(Value::as_str) != Some("hello") {
            log::warn!(
                "{peer} sent {:?} before hello; ignoring it",
                obj.get("type")
            );
            return;
        }
        let mode = match obj.get("mode").and_then(Value::as_str) {
            Some("grabber") => {
                log::info!(
                    "{peer} is grabbing {}",
                    obj.get("url").and_then(Value::as_str).unwrap_or("None")
                );
                Mode::Grabber
            }
            Some("dashboard") => {
                let ua = obj
                    .get("user_agent")
                    .and_then(Value::as_str)
                    .unwrap_or("(no User-Agent)");
                log::info!("{peer} is dashboarding with {ua}");
                Mode::Dashboard
            }
            other => {
                log::warn!("{peer} sent hello with unknown mode {other:?}; ignoring it");
                return;
            }
        };
        if let Some(c) = self.clients.lock().unwrap().get_mut(&id) {
            c.mode = Some(mode);
        }
    }

    async fn serve_socket(self: Arc<Self>, socket: WebSocket, peer: String) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<Utf8Bytes>();
        let backlog = Arc::new(AtomicUsize::new(0));
        log::info!("{peer} connected");
        self.clients.lock().unwrap().insert(
            id,
            Client {
                peer: peer.clone(),
                mode: None,
                tx,
                backlog: backlog.clone(),
                dropping: false,
            },
        );
        let (mut sink, mut stream) = socket.split();
        let writer = tokio::spawn(async move {
            while let Some(payload) = rx.recv().await {
                let len = payload.len();
                let sent = sink.send(Message::Text(payload)).await;
                backlog.fetch_sub(len, Ordering::Relaxed);
                if sent.is_err() {
                    break;
                }
            }
        });
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                Message::Text(t) => self.handle_text(id, &peer, t.as_bytes()),
                Message::Binary(b) => self.handle_text(id, &peer, &b),
                Message::Close(_) => break,
                _ => {}
            }
        }
        writer.abort();
        let remaining = {
            let mut clients = self.clients.lock().unwrap();
            clients.remove(&id);
            clients.len()
        };
        log::info!("{peer} disconnected ({remaining} connected)");
    }
}

fn page(status: StatusCode, content_type: &'static str, body: &'static [u8]) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        // Revalidate on every load so an upgrade never leaves a stale module cached.
        .header(header::CACHE_CONTROL, "no-cache")
        .header("X-Frame-Options", "DENY")
        .body(Body::from(body))
        .unwrap()
}

async fn handle(hub: Arc<Hub>, peer: SocketAddr, req: Request) -> Response {
    let (mut parts, _body) = req.into_parts();
    if let Ok(ws) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        let peer = format!("tcp:{peer}");
        return ws
            .max_message_size(MAX_MESSAGE_BYTES)
            .max_frame_size(MAX_MESSAGE_BYTES)
            .on_upgrade(move |socket| hub.serve_socket(socket, peer));
    }
    match assets::lookup(parts.uri.path()) {
        Some(asset) => page(StatusCode::OK, asset.content_type, asset.body),
        None => page(StatusCode::NOT_FOUND, assets::HTML, assets::NOT_FOUND_PAGE),
    }
}

/// Build the HTTP/WebSocket application.
pub fn app(hub: Arc<Hub>) -> axum::Router {
    axum::Router::new().fallback(
        move |ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request| {
            let hub = hub.clone();
            async move { handle(hub, peer, req).await.into_response() }
        },
    )
}

struct ServerLogger {
    level: log::LevelFilter,
}

impl log::Log for ServerLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level
            && (m.target().starts_with("grabsite") || self.level >= log::LevelFilter::Debug)
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = match record.level() {
            log::Level::Warn => "WARNING",
            l => l.as_str(),
        };
        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
        eprintln!("{stamp} {level:<7} {}", record.args());
    }

    fn flush(&self) {}
}

/// Run gs-server until killed. Returns the process exit code on failure.
pub async fn run() -> i32 {
    let level = crate::log_level();
    let logger: &'static ServerLogger = Box::leak(Box::new(ServerLogger { level }));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
    let ports = match crate::parse_ports(&crate::grab_site_port_env()) {
        Ok(p) => p,
        Err(e) => {
            log::error!("{e}");
            return 1;
        }
    };
    // Loopback by default: the dashboard has no authentication, so anyone who
    // can reach the port could inject events. Set GRAB_SITE_INTERFACE to expose it.
    let interface = std::env::var("GRAB_SITE_INTERFACE").unwrap_or_else(|_| "127.0.0.1".into());
    let hub = Arc::new(Hub::default());
    let mut listeners = Vec::new();
    for port in ports {
        match tokio::net::TcpListener::bind((interface.as_str(), port)).await {
            Ok(l) => {
                log::info!("grab-site server listening on {interface}:{port}");
                listeners.push(l);
            }
            Err(e) => {
                // Ports already bound are released when the process exits.
                log::error!("Cannot listen on {interface}:{port}: {e}");
                return 1;
            }
        }
    }
    let mut tasks = tokio::task::JoinSet::new();
    for listener in listeners {
        let app = app(hub.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tasks.spawn(async move { axum::serve(listener, app).await });
    }
    while let Some(result) = tasks.join_next().await {
        if let Ok(Err(e)) = result {
            log::error!("Server failed: {e}");
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => panic!(),
        }
    }

    fn job() -> Value {
        json!({"ident": "abc", "url": "http://e.com/", "started_at": 1.5})
    }

    #[test]
    fn valid_download_is_forwarded_with_wget_code() {
        let m = obj(
            json!({"type": "download", "job_data": job(), "url": "http://e.com/", "response_code": 200, "response_message": "OK"}),
        );
        let Verdict::Forward(out) = check_grabber_message("p", &m) else {
            panic!()
        };
        assert_eq!(out["wget_code"], "OK");
        assert_eq!(out["response_code"], 200);
        assert!(out.get("response_message").is_none());
    }

    #[test]
    fn bad_messages_are_dropped() {
        let cases = [
            json!({"type": "nope", "job_data": job()}),
            json!({"type": "stdout", "message": "x"}),
            json!({"type": "stdout", "job_data": "x", "message": "x"}),
            json!({"type": "stdout", "job_data": {"ident": "a", "url": "u"}, "message": "x"}),
            json!({"type": "stdout", "job_data": {"ident": "a", "url": "u", "started_at": "1"}, "message": "x"}),
            json!({"type": "stdout", "job_data": {"ident": "a", "url": "u", "started_at": true}, "message": "x"}),
            json!({"type": "stdout", "job_data": job()}),
            json!({"type": "stdout", "job_data": job(), "message": 5}),
            json!({"type": "download", "job_data": job(), "url": "u", "response_code": "200", "response_message": ""}),
            json!({"type": "download", "job_data": job(), "url": "u", "response_code": true, "response_message": ""}),
            json!({"type": "ignore", "job_data": job(), "url": "u"}),
        ];
        for case in cases {
            let v = check_grabber_message("p", &obj(case.clone()));
            assert!(!matches!(v, Verdict::Forward(_)), "{case}");
        }
    }

    #[test]
    fn integer_and_float_started_at_are_forwarded() {
        for started_at in [json!(1), json!(1.25)] {
            let m = obj(
                json!({"type": "stderr", "job_data": {"ident": "a", "url": "u", "started_at": started_at}, "message": "m"}),
            );
            assert!(matches!(
                check_grabber_message("p", &m),
                Verdict::Forward(_)
            ));
        }
    }

    #[test]
    fn fatal_lines_must_be_delivered() {
        let m = |s: &str| json!({"type": "stdout", "message": s});
        assert!(must_deliver(&m(
            "Finished grab abc http://x/ with exit code 0\n"
        )));
        assert!(must_deliver(&m(
            "x\nFinished grab abc http://x/ with exit code 4\n"
        )));
        assert!(must_deliver(&m("ERROR: No space left on device\n")));
        assert!(!must_deliver(&m("http://x/ ...\n")));
        assert!(!must_deliver(
            &json!({"type": "download", "message": "Finished grab a b with exit code 0"})
        ));
    }

    #[test]
    fn stalled_dashboard_is_skipped_and_resumes() {
        let hub = Hub::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let backlog = Arc::new(AtomicUsize::new(0));
        hub.clients.lock().unwrap().insert(
            1,
            Client {
                peer: "d".into(),
                mode: Some(Mode::Dashboard),
                tx,
                backlog: backlog.clone(),
                dropping: false,
            },
        );
        let (gtx, mut grx) = mpsc::unbounded_channel();
        hub.clients.lock().unwrap().insert(
            2,
            Client {
                peer: "g".into(),
                mode: Some(Mode::Grabber),
                tx: gtx,
                backlog: Arc::new(AtomicUsize::new(0)),
                dropping: false,
            },
        );
        let msg = json!({"type": "stdout", "message": "hello"});
        hub.broadcast(&msg);
        assert!(rx.try_recv().is_ok());
        assert!(grx.try_recv().is_err(), "grabbers don't get messages");
        backlog.store(MAX_DASHBOARD_BACKLOG + 1, Ordering::Relaxed);
        hub.broadcast(&msg);
        assert!(rx.try_recv().is_err());
        hub.broadcast(&json!({"type": "stdout", "message": "Finished grab a b with exit code 0"}));
        assert!(rx.try_recv().is_ok(), "fatal lines still delivered");
        backlog.store(0, Ordering::Relaxed);
        hub.broadcast(&msg);
        assert!(rx.try_recv().is_ok());
    }
}
