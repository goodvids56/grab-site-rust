//! Terminal output for grab-site, mirrored to the dashboard and the crawl log.
//!
//! Log messages at INFO and below go to stdout as plain lines; WARNING and up
//! go to stderr as "LEVEL: message". Every log line is also sent to the
//! dashboard (as a "stdout" or "stderr" event) and appended to DIR/wpull.log.

use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// The crawl's state, sent with every dashboard event.
#[derive(Clone, Debug, Serialize)]
pub struct JobData {
    pub ident: String,
    pub url: String,
    pub started_at: f64,
    /// The counters below start at 0 in every process, so rates are measured from here.
    pub resumed_at: f64,
    pub max_content_length: i64,
    pub suppress_ignore_reports: bool,
    pub video: bool,
    pub scrape: bool,
    pub concurrency: u64,
    pub bytes_downloaded: u64,
    pub items_queued: u64,
    pub items_downloaded: u64,
    pub delay_min: u64,
    pub delay_max: u64,
    pub r1xx: u64,
    pub r2xx: u64,
    pub r3xx: u64,
    pub r4xx: u64,
    pub r5xx: u64,
    pub runk: u64,
}

/// The dashboard's queue holds this many events; more are dropped.
pub const DASHBOARD_QUEUE_SIZE: usize = 250;

/// Sends events to the dashboard client task.
pub struct Dashboard {
    tx: mpsc::Sender<Value>,
    pub job_data: Arc<Mutex<JobData>>,
    dropping: AtomicBool,
}

impl Dashboard {
    pub fn new(job_data: Arc<Mutex<JobData>>) -> (Dashboard, mpsc::Receiver<Value>) {
        let (tx, rx) = mpsc::channel(DASHBOARD_QUEUE_SIZE);
        (
            Dashboard {
                tx,
                job_data,
                dropping: AtomicBool::new(false),
            },
            rx,
        )
    }

    /// Queue an event, with a snapshot of job_data as it is now.
    pub fn put(&self, kind: &str, mut fields: Value) {
        let job = self.job_data.lock().unwrap().clone();
        fields["type"] = json!(kind);
        fields["job_data"] = serde_json::to_value(job).unwrap_or(Value::Null);
        match self.tx.try_send(fields) {
            Ok(()) => self.dropping.store(false, Ordering::Relaxed),
            Err(mpsc::error::TrySendError::Full(_)) => {
                // The dashboard is slower than the crawl. Say so once, and set the
                // flag before logging: the log line comes back here.
                if !self.dropping.swap(true, Ordering::Relaxed) {
                    log::warn!("Dashboard queue is full; dropping events until it has room");
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    /// Wait until the client has taken every queued event, or the timeout passes.
    pub async fn drain(&self, timeout: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        while self.tx.capacity() < self.tx.max_capacity() && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}

static DASHBOARD: OnceLock<Dashboard> = OnceLock::new();

/// Install the dashboard that log lines are mirrored to.
pub fn set_dashboard(d: Dashboard) -> &'static Dashboard {
    let _ = DASHBOARD.set(d);
    DASHBOARD.get().unwrap()
}

pub fn dashboard() -> Option<&'static Dashboard> {
    DASHBOARD.get()
}

/// Print a line to the terminal only (not the dashboard or log).
pub fn print_to_terminal(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{s}");
    let _ = out.flush();
}

struct CrawlLogger {
    level: log::LevelFilter,
    log_file: Mutex<Option<File>>,
}

static LOGGER: OnceLock<CrawlLogger> = OnceLock::new();

fn level_name(level: log::Level) -> &'static str {
    match level {
        log::Level::Error => "ERROR",
        log::Level::Warn => "WARNING",
        log::Level::Info => "INFO",
        log::Level::Debug => "DEBUG",
        log::Level::Trace => "TRACE",
    }
}

impl log::Log for CrawlLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // Only grab-site's own messages, unless debugging.
        metadata.level() <= self.level
            && (metadata.target().starts_with("grabsite") || self.level >= log::LevelFilter::Debug)
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let msg = record.args().to_string();
        let (line, stream) = if record.level() <= log::Level::Warn {
            (format!("{}: {msg}\n", level_name(record.level())), "stderr")
        } else {
            (format!("{msg}\n"), "stdout")
        };
        if stream == "stderr" {
            let _ = std::io::stderr().lock().write_all(line.as_bytes());
        } else {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(line.as_bytes());
            let _ = out.flush();
        }
        if let Some(f) = self.log_file.lock().unwrap().as_mut() {
            let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(f, "{stamp} {} {msg}", level_name(record.level()));
        }
        if let Some(d) = dashboard() {
            d.put(stream, json!({ "message": line }));
        }
    }

    fn flush(&self) {
        let _ = std::io::stdout().flush();
        if let Some(f) = self.log_file.lock().unwrap().as_mut() {
            let _ = f.flush();
        }
    }
}

/// Install the crawl logger (once per process).
pub fn init_logging(level: log::LevelFilter) {
    let logger = LOGGER.get_or_init(|| CrawlLogger {
        level,
        log_file: Mutex::new(None),
    });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
}

/// Also append log lines to this file from now on.
pub fn set_log_file(file: File) {
    if let Some(logger) = LOGGER.get() {
        *logger.log_file.lock().unwrap() = Some(file);
    }
}

/// Append a line to the crawl log file only.
pub fn log_file_line(msg: &str) {
    if let Some(logger) = LOGGER.get() {
        if let Some(f) = logger.log_file.lock().unwrap().as_mut() {
            let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(f, "{stamp} {msg}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> JobData {
        JobData {
            ident: "id".into(),
            url: "http://e.com/".into(),
            started_at: 1.0,
            resumed_at: 2.0,
            max_content_length: -1,
            suppress_ignore_reports: true,
            video: true,
            scrape: true,
            concurrency: 2,
            bytes_downloaded: 0,
            items_queued: 0,
            items_downloaded: 0,
            delay_min: 0,
            delay_max: 0,
            r1xx: 0,
            r2xx: 0,
            r3xx: 0,
            r4xx: 0,
            r5xx: 0,
            runk: 0,
        }
    }

    #[tokio::test]
    async fn events_carry_a_snapshot_of_job_data() {
        let jd = Arc::new(Mutex::new(job()));
        let (d, mut rx) = Dashboard::new(jd.clone());
        d.put("download", json!({"url": "u"}));
        jd.lock().unwrap().r2xx = 5;
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev["type"], "download");
        assert_eq!(ev["job_data"]["r2xx"], 0);
        assert_eq!(ev["job_data"]["ident"], "id");
    }

    #[tokio::test]
    async fn full_queue_drops_and_recovers() {
        let jd = Arc::new(Mutex::new(job()));
        let (d, mut rx) = Dashboard::new(jd);
        for _ in 0..DASHBOARD_QUEUE_SIZE + 10 {
            d.put("stdout", json!({"message": "x"}));
        }
        assert!(d.dropping.load(Ordering::Relaxed));
        rx.recv().await.unwrap();
        d.put("stdout", json!({"message": "y"}));
        assert!(!d.dropping.load(Ordering::Relaxed));
    }
}
