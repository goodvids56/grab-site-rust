//! A small HTTP/1.1 client made for archiving.
//!
//! General-purpose clients hide the bytes on the wire: they reorder and
//! re-case headers and undo the transfer encoding. A WARC must record exactly
//! what was sent and received, so this client writes its own request bytes
//! and keeps the raw response bytes (status line, headers, and body with any
//! chunked framing) while also producing the decoded payload for scraping.
//!
//! Connections are kept alive and reused per (scheme, host, port).
//! Certificates are not checked: an archive should capture a site even when
//! its certificate is expired or self-signed.

use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use url::{Host, Position, Url};

/// What went wrong with a fetch; decides the crawl's exit code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// DNS, connect, reset, timeout.
    Network,
    /// TLS handshake failure.
    Ssl,
    /// The server sent something that is not HTTP.
    Protocol,
    /// Writing a temporary file failed.
    Io,
}

#[derive(Debug, Clone)]
pub struct FetchError {
    pub kind: ErrorKind,
    pub message: String,
}

impl FetchError {
    fn new(kind: ErrorKind, message: impl Into<String>) -> FetchError {
        FetchError {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

fn io_err(kind: ErrorKind, context: &str, e: std::io::Error) -> FetchError {
    FetchError::new(kind, format!("{context}: {e}"))
}

#[derive(Clone, Debug)]
pub struct HttpOptions {
    pub dns_timeout: Duration,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub inet4_only: bool,
}

impl Default for HttpOptions {
    fn default() -> Self {
        HttpOptions {
            dns_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(20),
            read_timeout: Duration::from_secs(900),
            inet4_only: true,
        }
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

type PoolKey = (String, String, u16);

struct Conn {
    stream: Pin<Box<dyn Stream>>,
    ip: IpAddr,
    /// Bytes read from the stream but not consumed yet.
    buf: Vec<u8>,
}

/// Header lines larger than this are refused, so a broken server can't make us buffer without limit.
const MAX_HEAD_BYTES: usize = 1 << 20;
const MAX_POOLED_PER_HOST: usize = 8;

pub struct HttpClient {
    tls: tokio_rustls::TlsConnector,
    pool: Mutex<HashMap<PoolKey, Vec<Conn>>>,
    pub options: HttpOptions,
}

/// The parsed status line and headers of a response.
#[derive(Clone, Debug)]
pub struct ResponseHead {
    /// "HTTP/1.1", "HTTP/1.0", or "ICY" for SHOUTcast servers.
    pub version: String,
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    /// The status line and headers exactly as received, including the blank line.
    pub raw: Vec<u8>,
}

impl ResponseHead {
    /// The first value of header name (case-insensitive), if present.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn header_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The Content-Length header as a number, or -1 if it is missing or invalid.
    pub fn content_length(&self) -> i64 {
        self.header("content-length")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(-1)
    }

    fn connection_tokens(&self) -> Vec<String> {
        self.header_all("connection")
            .flat_map(|v| v.split(','))
            .map(|t| t.trim().to_ascii_lowercase())
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Framing {
    None,
    Length(u64),
    Chunked,
    UntilClose,
}

/// A request that has been sent and whose response head has arrived.
pub struct Exchange {
    key: PoolKey,
    conn: Conn,
    pub request: Vec<u8>,
    pub head: ResponseHead,
    pub ip: IpAddr,
    framing: Framing,
}

/// Where a response body goes while it is read.
pub struct BodySink {
    /// Receives the raw response: head, then body bytes as received.
    pub raw: std::fs::File,
    pub raw_len: u64,
    block_hasher: Sha1,
    payload_hasher: Sha1,
    pub payload_len: u64,
    /// The payload (transfer decoding undone) is kept here if it stays under keep_limit.
    pub kept: Option<Vec<u8>>,
    keep_limit: usize,
}

impl BodySink {
    pub fn new(raw: std::fs::File, keep_limit: Option<usize>) -> BodySink {
        BodySink {
            raw,
            raw_len: 0,
            block_hasher: Sha1::new(),
            payload_hasher: Sha1::new(),
            payload_len: 0,
            kept: keep_limit.map(|_| Vec::new()),
            keep_limit: keep_limit.unwrap_or(0),
        }
    }

    fn raw(&mut self, data: &[u8]) -> Result<(), FetchError> {
        self.raw
            .write_all(data)
            .map_err(|e| io_err(ErrorKind::Io, "cannot write temporary file", e))?;
        self.block_hasher.update(data);
        self.raw_len += data.len() as u64;
        Ok(())
    }

    fn payload(&mut self, data: &[u8]) {
        self.payload_hasher.update(data);
        self.payload_len += data.len() as u64;
        if let Some(kept) = &mut self.kept {
            if kept.len() + data.len() > self.keep_limit {
                self.kept = None;
            } else {
                kept.extend_from_slice(data);
            }
        }
    }

    pub fn block_digest(&self) -> [u8; 20] {
        self.block_hasher.clone().finalize().into()
    }

    pub fn payload_digest(&self) -> [u8; 20] {
        self.payload_hasher.clone().finalize().into()
    }
}

impl HttpClient {
    pub fn new(options: HttpOptions) -> HttpClient {
        // ring builds everywhere without extra tools (aws-lc-rs needs cmake);
        // post-quantum key exchange doesn't matter for archiving.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
            .with_no_client_auth();
        HttpClient {
            tls: tokio_rustls::TlsConnector::from(Arc::new(config)),
            pool: Mutex::new(HashMap::new()),
            options,
        }
    }

    fn pool_key(url: &Url) -> Result<PoolKey, FetchError> {
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::new(ErrorKind::Protocol, "URL has no host"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| FetchError::new(ErrorKind::Protocol, "URL has no port"))?;
        Ok((url.scheme().to_string(), host.to_string(), port))
    }

    /// Build the request bytes for a GET of url.
    pub fn build_request(url: &Url, headers: &[(String, String)]) -> Vec<u8> {
        let target = &url[Position::BeforePath..Position::AfterQuery];
        let target = if target.is_empty() { "/" } else { target };
        let mut host = url.host_str().unwrap_or("").to_string();
        if let Some(port) = url.port() {
            host = format!("{host}:{port}");
        }
        let mut req = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("Connection: keep-alive\r\n\r\n");
        req.into_bytes()
    }

    /// Send a GET for url and read the response head.
    pub async fn send(
        &self,
        url: &Url,
        headers: &[(String, String)],
    ) -> Result<Exchange, FetchError> {
        let key = Self::pool_key(url)?;
        let request = Self::build_request(url, headers);
        // A pooled connection may have been closed by the server; if it fails
        // before any response arrives, try again once on a new connection.
        let pooled = self.pool.lock().unwrap().get_mut(&key).and_then(Vec::pop);
        if let Some(conn) = pooled {
            if let Ok(ex) = self.send_on(key.clone(), conn, &request).await {
                return Ok(ex);
            }
        }
        let conn = self.connect(url, &key).await?;
        self.send_on(key, conn, &request).await
    }

    async fn send_on(
        &self,
        key: PoolKey,
        mut conn: Conn,
        request: &[u8],
    ) -> Result<Exchange, FetchError> {
        let timeout = self.options.read_timeout;
        tokio::time::timeout(timeout, async {
            conn.stream.write_all(request).await?;
            conn.stream.flush().await
        })
        .await
        .map_err(|_| FetchError::new(ErrorKind::Network, "write timed out"))?
        .map_err(|e| io_err(ErrorKind::Network, "cannot send request", e))?;

        let mut head = read_head(&mut conn, timeout).await?;
        // Skip interim 1xx responses (but keep their bytes, which are part of the exchange).
        let mut interim = Vec::new();
        while (100..200).contains(&head.status) && head.status != 101 {
            interim.extend_from_slice(&head.raw);
            head = read_head(&mut conn, timeout).await?;
        }
        if !interim.is_empty() {
            interim.extend_from_slice(&head.raw);
            head.raw = interim;
        }
        let framing = framing_for(&head);
        let ip = conn.ip;
        Ok(Exchange {
            key,
            conn,
            request: request.to_vec(),
            head,
            ip,
            framing,
        })
    }

    async fn connect(&self, url: &Url, key: &PoolKey) -> Result<Conn, FetchError> {
        let port = key.2;
        let addrs: Vec<SocketAddr> = match url.host() {
            Some(Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
            Some(Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
            Some(Host::Domain(name)) => {
                let lookup = tokio::net::lookup_host((name, port));
                let found = tokio::time::timeout(self.options.dns_timeout, lookup)
                    .await
                    .map_err(|_| {
                        FetchError::new(
                            ErrorKind::Network,
                            format!("DNS lookup of {name} timed out"),
                        )
                    })?
                    .map_err(|e| {
                        io_err(
                            ErrorKind::Network,
                            &format!("DNS lookup of {name} failed"),
                            e,
                        )
                    })?;
                found
                    .filter(|a| !self.options.inet4_only || a.is_ipv4())
                    .collect()
            }
            None => return Err(FetchError::new(ErrorKind::Protocol, "URL has no host")),
        };
        if addrs.is_empty() {
            return Err(FetchError::new(
                ErrorKind::Network,
                format!("no usable address for {}", key.1),
            ));
        }
        let mut last_error = None;
        for addr in addrs {
            match tokio::time::timeout(self.options.connect_timeout, TcpStream::connect(addr)).await
            {
                Ok(Ok(tcp)) => {
                    let _ = tcp.set_nodelay(true);
                    return self.wrap(tcp, addr.ip(), url, key).await;
                }
                Ok(Err(e)) => {
                    last_error = Some(io_err(
                        ErrorKind::Network,
                        &format!("cannot connect to {addr}"),
                        e,
                    ))
                }
                Err(_) => {
                    last_error = Some(FetchError::new(
                        ErrorKind::Network,
                        format!("connecting to {addr} timed out"),
                    ))
                }
            }
        }
        Err(last_error.unwrap())
    }

    async fn wrap(
        &self,
        tcp: TcpStream,
        ip: IpAddr,
        url: &Url,
        key: &PoolKey,
    ) -> Result<Conn, FetchError> {
        if key.0 != "https" {
            return Ok(Conn {
                stream: Box::pin(tcp),
                ip,
                buf: Vec::new(),
            });
        }
        let server_name = match url.host() {
            Some(Host::Ipv4(ip)) => ServerName::IpAddress(IpAddr::V4(ip).into()),
            Some(Host::Ipv6(ip)) => ServerName::IpAddress(IpAddr::V6(ip).into()),
            _ => ServerName::try_from(key.1.clone()).map_err(|e| {
                FetchError::new(
                    ErrorKind::Ssl,
                    format!("bad TLS server name {}: {e}", key.1),
                )
            })?,
        };
        let tls = tokio::time::timeout(
            self.options.connect_timeout,
            self.tls.connect(server_name, tcp),
        )
        .await
        .map_err(|_| FetchError::new(ErrorKind::Ssl, "TLS handshake timed out"))?
        .map_err(|e| io_err(ErrorKind::Ssl, "TLS handshake failed", e))?;
        Ok(Conn {
            stream: Box::pin(tls),
            ip,
            buf: Vec::new(),
        })
    }

    fn give_back(&self, key: PoolKey, conn: Conn) {
        let mut pool = self.pool.lock().unwrap();
        let conns = pool.entry(key).or_default();
        if conns.len() < MAX_POOLED_PER_HOST {
            conns.push(conn);
        }
    }

    /// Read the body of ex into sink. The connection is reused afterwards if possible.
    pub async fn read_body(&self, ex: Exchange, sink: &mut BodySink) -> Result<(), FetchError> {
        let Exchange {
            key,
            mut conn,
            head,
            framing,
            ..
        } = ex;
        sink.raw(&head.raw)?;
        let timeout = self.options.read_timeout;
        match framing {
            Framing::None => {}
            Framing::Length(n) => {
                let mut left = n;
                while left > 0 {
                    let chunk = read_some(&mut conn, timeout, left as usize).await?;
                    if chunk.is_empty() {
                        return Err(FetchError::new(
                            ErrorKind::Network,
                            format!("connection closed after {} of {n} body bytes", n - left),
                        ));
                    }
                    left -= chunk.len() as u64;
                    sink.raw(&chunk)?;
                    sink.payload(&chunk);
                }
            }
            Framing::UntilClose => loop {
                let chunk = read_some(&mut conn, timeout, 64 * 1024).await?;
                if chunk.is_empty() {
                    break;
                }
                sink.raw(&chunk)?;
                sink.payload(&chunk);
            },
            Framing::Chunked => read_chunked(&mut conn, timeout, sink).await?,
        }
        let tokens = head.connection_tokens();
        let keep_alive = if head.version == "HTTP/1.1" {
            !tokens.iter().any(|t| t == "close")
        } else {
            tokens.iter().any(|t| t == "keep-alive")
        };
        if keep_alive
            && matches!(
                framing,
                Framing::Length(_) | Framing::Chunked | Framing::None
            )
            && conn.buf.is_empty()
        {
            self.give_back(key, conn);
        }
        Ok(())
    }
}

fn framing_for(head: &ResponseHead) -> Framing {
    if head.version == "ICY"
        || (100..200).contains(&head.status)
        || head.status == 204
        || head.status == 304
    {
        return if head.version == "ICY" {
            Framing::UntilClose
        } else {
            Framing::None
        };
    }
    let chunked = head
        .header_all("transfer-encoding")
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case("chunked"));
    if chunked {
        return Framing::Chunked;
    }
    match head
        .header("content-length")
        .map(|v| v.trim().parse::<u64>())
    {
        Some(Ok(n)) => Framing::Length(n),
        _ => Framing::UntilClose,
    }
}

/// Read up to max bytes, taking buffered bytes first. Empty means end of stream.
async fn read_some(conn: &mut Conn, timeout: Duration, max: usize) -> Result<Vec<u8>, FetchError> {
    if !conn.buf.is_empty() {
        let n = conn.buf.len().min(max);
        return Ok(conn.buf.drain(..n).collect());
    }
    let mut buf = vec![0u8; max.clamp(1, 64 * 1024)];
    let n = tokio::time::timeout(timeout, conn.stream.read(&mut buf))
        .await
        .map_err(|_| FetchError::new(ErrorKind::Network, "read timed out"))?
        .map_err(|e| io_err(ErrorKind::Network, "read failed", e))?;
    buf.truncate(n);
    Ok(buf)
}

/// Make sure conn.buf holds at least one more byte; false at end of stream.
async fn fill(conn: &mut Conn, timeout: Duration) -> Result<bool, FetchError> {
    let mut buf = vec![0u8; 16 * 1024];
    let n = tokio::time::timeout(timeout, conn.stream.read(&mut buf))
        .await
        .map_err(|_| FetchError::new(ErrorKind::Network, "read timed out"))?
        .map_err(|e| io_err(ErrorKind::Network, "read failed", e))?;
    conn.buf.extend_from_slice(&buf[..n]);
    Ok(n > 0)
}

/// Read one line, including its line ending.
async fn read_line(conn: &mut Conn, timeout: Duration, max: usize) -> Result<Vec<u8>, FetchError> {
    loop {
        if let Some(i) = conn.buf.iter().position(|&b| b == b'\n') {
            return Ok(conn.buf.drain(..=i).collect());
        }
        if conn.buf.len() > max {
            return Err(FetchError::new(ErrorKind::Protocol, "line too long"));
        }
        if !fill(conn, timeout).await? {
            return Err(FetchError::new(
                ErrorKind::Network,
                "connection closed in the middle of a line",
            ));
        }
    }
}

async fn read_head(conn: &mut Conn, timeout: Duration) -> Result<ResponseHead, FetchError> {
    let mut raw = Vec::new();
    loop {
        let line = match read_line(conn, timeout, MAX_HEAD_BYTES).await {
            Ok(line) => line,
            Err(e) if raw.is_empty() && conn.buf.is_empty() => {
                return Err(FetchError::new(
                    ErrorKind::Network,
                    format!("no response: {e}"),
                ));
            }
            Err(e) => return Err(e),
        };
        let blank = line == b"\r\n" || line == b"\n";
        if blank && raw.is_empty() {
            // Tolerate stray blank lines before the status line.
            continue;
        }
        raw.extend_from_slice(&line);
        if blank {
            break;
        }
        if raw.len() > MAX_HEAD_BYTES {
            return Err(FetchError::new(
                ErrorKind::Protocol,
                "response headers too large",
            ));
        }
    }
    parse_head(raw)
}

/// Parse a response head: a status line, then header lines.
pub fn parse_head(raw: Vec<u8>) -> Result<ResponseHead, FetchError> {
    let first_end = raw.iter().position(|&b| b == b'\n').unwrap_or(raw.len());
    let status_line = String::from_utf8_lossy(&raw[..first_end])
        .trim_end()
        .to_string();
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("").to_string();
    if !(version.starts_with("HTTP/") || version == "ICY") {
        return Err(FetchError::new(
            ErrorKind::Protocol,
            format!("not an HTTP response: {status_line:?}"),
        ));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| {
            FetchError::new(
                ErrorKind::Protocol,
                format!("bad status line: {status_line:?}"),
            )
        })?;
    let reason = parts.next().unwrap_or("").trim().to_string();

    let mut headers = Vec::new();
    let rest = &raw[(first_end + 1).min(raw.len())..];
    let mut current: Option<(String, String)> = None;
    for line in rest.split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            // Obsolete line folding: continue the previous header's value.
            if let Some((_, v)) = &mut current {
                v.push(' ');
                v.push_str(line.trim());
            }
            continue;
        }
        if let Some(h) = current.take() {
            headers.push(h);
        }
        if let Some((k, v)) = line.split_once(':') {
            current = Some((k.trim().to_string(), v.trim().to_string()));
        }
    }
    if let Some(h) = current {
        headers.push(h);
    }
    Ok(ResponseHead {
        version,
        status,
        reason,
        headers,
        raw,
    })
}

async fn read_chunked(
    conn: &mut Conn,
    timeout: Duration,
    sink: &mut BodySink,
) -> Result<(), FetchError> {
    loop {
        let line = read_line(conn, timeout, 64 * 1024).await?;
        sink.raw(&line)?;
        let text = String::from_utf8_lossy(&line);
        let size_text = text.split(';').next().unwrap_or("").trim();
        let size = u64::from_str_radix(size_text, 16).map_err(|_| {
            FetchError::new(ErrorKind::Protocol, format!("bad chunk size {size_text:?}"))
        })?;
        if size == 0 {
            // Trailers, up to a blank line. A server that just closes is tolerated.
            loop {
                match read_line(conn, timeout, 64 * 1024).await {
                    Ok(line) => {
                        sink.raw(&line)?;
                        if line == b"\r\n" || line == b"\n" {
                            return Ok(());
                        }
                    }
                    Err(_) => return Ok(()),
                }
            }
        }
        let mut left = size;
        while left > 0 {
            let chunk = read_some(conn, timeout, left.min(64 * 1024) as usize).await?;
            if chunk.is_empty() {
                return Err(FetchError::new(
                    ErrorKind::Network,
                    "connection closed in the middle of a chunk",
                ));
            }
            left -= chunk.len() as u64;
            sink.raw(&chunk)?;
            sink.payload(&chunk);
        }
        let crlf = read_line(conn, timeout, 64 * 1024).await?;
        sink.raw(&crlf)?;
    }
}

#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Download a small file, such as an --input-file, into memory, following
/// redirects.
pub async fn download(url: &str) -> Result<Vec<u8>, String> {
    let fail = |e: &dyn std::fmt::Display| format!("Cannot download {url}: {e}");
    let timeout = Duration::from_secs(60);
    let client = HttpClient::new(HttpOptions {
        read_timeout: timeout,
        connect_timeout: timeout,
        dns_timeout: timeout,
        inet4_only: false,
    });
    let headers = vec![(
        "User-Agent".to_string(),
        format!("grab-site/{}", crate::VERSION),
    )];
    let mut current = Url::parse(url).map_err(|e| fail(&e))?;
    for _ in 0..10 {
        let ex = client
            .send(&current, &headers)
            .await
            .map_err(|e| fail(&e))?;
        let status = ex.head.status;
        let location = ex.head.header("location").map(String::from);
        let tmp = tempfile::tempfile().map_err(|e| fail(&e))?;
        let mut sink = BodySink::new(tmp, Some(usize::MAX));
        client
            .read_body(ex, &mut sink)
            .await
            .map_err(|e| fail(&e))?;
        if (300..400).contains(&status) {
            if let Some(loc) = location {
                current = current
                    .join(&loc)
                    .map_err(|e| fail(&format!("bad redirect from {current}: {e}")))?;
                continue;
            }
        }
        if !(200..300).contains(&status) {
            return Err(fail(&format!("HTTP status {status}")));
        }
        return Ok(sink.kept.unwrap_or_default());
    }
    Err(fail(&"too many redirects"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_head() {
        let h = parse_head(
            b"HTTP/1.1 404 Not Found\r\nContent-Type: text/html\r\nX-Long: a\r\n b\r\n\r\n"
                .to_vec(),
        )
        .unwrap();
        assert_eq!(h.version, "HTTP/1.1");
        assert_eq!(h.status, 404);
        assert_eq!(h.reason, "Not Found");
        assert_eq!(h.header("content-type"), Some("text/html"));
        assert_eq!(h.header("x-long"), Some("a b"));
        assert_eq!(h.content_length(), -1);
    }

    #[test]
    fn parses_icy() {
        let h = parse_head(b"ICY 200 OK\r\nicy-name: x\r\n\r\n".to_vec()).unwrap();
        assert_eq!(h.version, "ICY");
        assert_eq!(framing_for(&h), Framing::UntilClose);
    }

    #[test]
    fn rejects_non_http() {
        assert!(parse_head(b"SSH-2.0-OpenSSH\r\n\r\n".to_vec()).is_err());
    }

    #[test]
    fn framing() {
        let h = |s: &str| parse_head(s.as_bytes().to_vec()).unwrap();
        assert_eq!(
            framing_for(&h("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n")),
            Framing::Length(5)
        );
        assert_eq!(
            framing_for(&h(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n"
            )),
            Framing::Chunked
        );
        assert_eq!(
            framing_for(&h("HTTP/1.1 304 Not Modified\r\n\r\n")),
            Framing::None
        );
        assert_eq!(
            framing_for(&h("HTTP/1.0 200 OK\r\n\r\n")),
            Framing::UntilClose
        );
    }

    #[test]
    fn request_bytes() {
        let url = Url::parse("http://example.com:8080/a b?x=1#frag").unwrap();
        let req = HttpClient::build_request(&url, &[("User-Agent".into(), "t".into())]);
        assert_eq!(
            String::from_utf8(req).unwrap(),
            "GET /a%20b?x=1 HTTP/1.1\r\nHost: example.com:8080\r\nUser-Agent: t\r\nConnection: keep-alive\r\n\r\n"
        );
    }
}
