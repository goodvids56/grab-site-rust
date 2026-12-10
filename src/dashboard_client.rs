//! Sends a crawl's events to gs-server over a WebSocket, reconnecting with
//! backoff whenever the connection drops.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::SinkExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// A backoff delay that grows by multiplier on every call to decay(), up to maximum.
pub struct Decayer {
    initial: f64,
    multiplier: f64,
    maximum: f64,
    current: f64,
}

impl Decayer {
    pub fn new(initial: f64, multiplier: f64, maximum: f64) -> Decayer {
        let mut d = Decayer {
            initial,
            multiplier,
            maximum,
            current: 0.0,
        };
        d.reset();
        d
    }

    /// Restart the sequence: the next decay() returns initial.
    pub fn reset(&mut self) {
        self.current = self.initial / self.multiplier;
    }

    pub fn decay(&mut self) -> f64 {
        self.current = (self.current * self.multiplier).min(self.maximum);
        self.current
    }
}

/// The ws:// URL of gs-server, from GRAB_SITE_HOST and GRAB_SITE_PORT.
pub fn server_url(host: &str, ports: &[u16]) -> String {
    // An IPv6 address must be bracketed in a URL: ws://[::1]:29000.
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    // GRAB_SITE_PORT may list several ports for gs-server; connect to the first.
    format!("ws://{host}:{}", ports[0])
}

static CONNECTED: AtomicBool = AtomicBool::new(false);

/// True while the sender has a working connection to gs-server.
pub fn is_connected() -> bool {
    CONNECTED.load(Ordering::Relaxed)
}

/// Send events from rx to the server at uri, forever.
pub async fn sender(uri: String, start_url: String, mut rx: mpsc::Receiver<Value>) {
    let mut decayer = Decayer::new(0.25, 1.5, 8.0);
    // A message already taken from the queue but not yet sent. It is kept
    // across reconnects, so a failed send is retried rather than lost.
    let mut pending: Option<String> = None;
    loop {
        let result: Result<(), String> = async {
            let (mut ws, _) = tokio_tungstenite::connect_async(&uri)
                .await
                .map_err(|e| e.to_string())?;
            log::info!("Connected to {uri}");
            CONNECTED.store(true, Ordering::Relaxed);
            decayer.reset();
            let hello = json!({"type": "hello", "mode": "grabber", "url": start_url}).to_string();
            ws.send(Message::text(hello))
                .await
                .map_err(|e| e.to_string())?;
            loop {
                if pending.is_none() {
                    match rx.recv().await {
                        Some(obj) => pending = Some(obj.to_string()),
                        None => {
                            let _ = ws.close(None).await;
                            return Ok(());
                        }
                    }
                }
                ws.send(Message::text(pending.clone().unwrap()))
                    .await
                    .map_err(|e| e.to_string())?;
                pending = None;
            }
        }
        .await;
        match result {
            Ok(()) => return,
            Err(e) => {
                CONNECTED.store(false, Ordering::Relaxed);
                let delay = decayer.decay();
                log::warn!("Disconnected from ws:// server: {e}");
                log::info!("Reconnecting in {delay:.2} s");
                tokio::time::sleep(Duration::from_secs_f64(delay)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decayer() {
        let mut d = Decayer::new(0.25, 1.5, 8.0);
        assert_eq!(d.decay(), 0.25);
        assert_eq!(d.decay(), 0.375);
        for _ in 0..20 {
            d.decay();
        }
        assert_eq!(d.decay(), 8.0);
        d.reset();
        assert_eq!(d.decay(), 0.25);
    }

    #[test]
    fn urls() {
        assert_eq!(
            server_url("127.0.0.1", &[29000, 29001]),
            "ws://127.0.0.1:29000"
        );
        assert_eq!(server_url("::1", &[1]), "ws://[::1]:1");
        assert_eq!(server_url("[::1]", &[1]), "ws://[::1]:1");
        assert_eq!(server_url("gs-server", &[5]), "ws://gs-server:5");
    }
}
