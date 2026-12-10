//! WARC 1.0 output: request and response records for every fetch, rolled
//! over into numbered segments, with a CDX index.
//!
//! Each record is its own gzip member. Before an exchange's records are
//! written, a journal file `<warc>-wpullinc` records the WARC's length; it is
//! removed once the records are complete. If the process dies in between,
//! `grab-site --resume` truncates the WARC back to that offset (see
//! [`recover_journals`]).

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::write::GzEncoder;

pub const JOURNAL_SUFFIX: &str = "-wpullinc";

#[derive(Clone, Debug)]
pub struct WarcConfig {
    /// DIR/warc_name; files are named "<prefix>-00000.warc.gz", ...
    pub prefix: PathBuf,
    pub max_size: u64,
    pub compress: bool,
    pub cdx: bool,
    /// Move finished WARC and CDX files into this directory.
    pub move_to: Option<PathBuf>,
    /// The warcinfo record's fields.
    pub warcinfo: Vec<(String, String)>,
    /// Where to report each finished file (e.g. for uploading).
    pub notify: Option<FinishedFiles>,
    /// File names that must not be reused for new segments even though no
    /// such file exists any more (e.g. uploaded and deleted).
    pub taken_names: Vec<String>,
}

/// Which finished files to report, and the channel to report them on.
#[derive(Clone, Debug)]
pub struct FinishedFiles {
    pub tx: tokio::sync::mpsc::UnboundedSender<PathBuf>,
    pub warc: bool,
    pub meta: bool,
    pub cdx: bool,
}

/// One HTTP request and response, ready to be written.
pub struct Exchange<'a> {
    pub url: &'a str,
    pub ip: Option<IpAddr>,
    pub date: DateTime<Utc>,
    pub request: &'a [u8],
    /// The raw response (head and body) is read from here.
    pub response: &'a mut File,
    pub response_len: u64,
    pub block_digest: [u8; 20],
    pub payload_digest: [u8; 20],
    pub status: u16,
    pub mime: &'a str,
    pub redirect: Option<&'a str>,
}

pub struct WarcWriter {
    cfg: WarcConfig,
    seq: u32,
    file: Option<File>,
    path: PathBuf,
    cdx: Option<BufWriter<File>>,
}

fn sha1_b32(digest: &[u8; 20]) -> String {
    data_encoding::BASE32.encode(digest)
}

fn record_id() -> String {
    format!("<urn:uuid:{}>", uuid::Uuid::new_v4())
}

fn warc_date(t: &DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn sha1(data: &[u8]) -> [u8; 20] {
    use sha1::Digest;
    sha1::Sha1::digest(data).into()
}

/// Move a file, falling back to copy-and-delete across filesystems.
pub fn move_file(from: &Path, to_dir: &Path) -> io::Result<PathBuf> {
    let to = to_dir.join(from.file_name().unwrap_or_default());
    if std::fs::rename(from, &to).is_err() {
        std::fs::copy(from, &to)?;
        std::fs::remove_file(from)?;
    }
    Ok(to)
}

impl WarcWriter {
    fn extension(&self) -> &'static str {
        if self.cfg.compress { "warc.gz" } else { "warc" }
    }

    fn segment_path(&self, seq: u32) -> PathBuf {
        let mut name = self.cfg.prefix.clone().into_os_string();
        name.push(format!("-{seq:05}.{}", self.extension()));
        PathBuf::from(name)
    }

    pub fn cdx_path(&self) -> PathBuf {
        let mut name = self.cfg.prefix.clone().into_os_string();
        name.push(".cdx");
        PathBuf::from(name)
    }

    pub fn meta_path(&self) -> PathBuf {
        let mut name = self.cfg.prefix.clone().into_os_string();
        name.push(format!("-meta.{}", self.extension()));
        PathBuf::from(name)
    }

    /// Open the writer. Segments that already exist (from a resumed crawl, here
    /// or in the finished WARC directory) are left alone and numbering continues after them.
    pub fn open(cfg: WarcConfig) -> io::Result<WarcWriter> {
        let mut w = WarcWriter {
            cfg,
            seq: 0,
            file: None,
            path: PathBuf::new(),
            cdx: None,
        };
        while w.segment_exists(w.seq) {
            w.seq += 1;
        }
        if w.cfg.cdx {
            let path = w.cdx_path();
            let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
            if f.metadata()?.len() == 0 {
                f.write_all(b" CDX a b m s k r M S V g u\n")?;
            }
            w.cdx = Some(BufWriter::new(f));
        }
        Ok(w)
    }

    fn segment_exists(&self, seq: u32) -> bool {
        let path = self.segment_path(seq);
        if path.exists() {
            return true;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if self.cfg.taken_names.iter().any(|t| t == name) {
                return true;
            }
        }
        match (&self.cfg.move_to, path.file_name()) {
            (Some(dir), Some(name)) => dir.join(name).exists(),
            _ => false,
        }
    }

    fn write_record(
        &self,
        out: &mut File,
        headers: &[(&str, String)],
        block: &mut dyn Read,
        block_len: u64,
    ) -> io::Result<()> {
        let mut head = String::from("WARC/1.0\r\n");
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str(&format!("Content-Length: {block_len}\r\n\r\n"));
        if self.cfg.compress {
            let mut gz = GzEncoder::new(BufWriter::new(&mut *out), Compression::default());
            gz.write_all(head.as_bytes())?;
            io::copy(&mut block.take(block_len), &mut gz)?;
            gz.write_all(b"\r\n\r\n")?;
            gz.finish()?.flush()?;
        } else {
            let mut bw = BufWriter::new(&mut *out);
            bw.write_all(head.as_bytes())?;
            io::copy(&mut block.take(block_len), &mut bw)?;
            bw.write_all(b"\r\n\r\n")?;
            bw.flush()?;
        }
        Ok(())
    }

    fn warcinfo_block(&self, filename: &str) -> (Vec<(&'static str, String)>, Vec<u8>) {
        let mut body = String::new();
        for (k, v) in &self.cfg.warcinfo {
            body.push_str(&format!("{k}: {v}\r\n"));
        }
        let body = body.into_bytes();
        let headers = vec![
            ("WARC-Type", "warcinfo".to_string()),
            ("WARC-Record-ID", record_id()),
            ("WARC-Date", warc_date(&Utc::now())),
            ("WARC-Filename", filename.to_string()),
            (
                "WARC-Block-Digest",
                format!("sha1:{}", sha1_b32(&sha1(&body))),
            ),
            ("Content-Type", "application/warc-fields".to_string()),
        ];
        (headers, body)
    }

    fn ensure_open(&mut self) -> io::Result<()> {
        if let Some(f) = &self.file {
            if f.metadata()?.len() < self.cfg.max_size {
                return Ok(());
            }
            self.close_segment()?;
        }
        while self.segment_exists(self.seq) {
            self.seq += 1;
        }
        self.path = self.segment_path(self.seq);
        self.seq += 1;
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&self.path)?;
        let filename = self
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let (headers, body) = self.warcinfo_block(&filename);
        self.write_record(&mut f, &headers, &mut &body[..], body.len() as u64)?;
        self.file = Some(f);
        Ok(())
    }

    fn close_segment(&mut self) -> io::Result<()> {
        if let Some(f) = self.file.take() {
            f.sync_all()?;
            drop(f);
            let path = match &self.cfg.move_to {
                Some(dir) => move_file(&self.path, dir)?,
                None => self.path.clone(),
            };
            self.report(path, |n| n.warc);
        }
        Ok(())
    }

    /// Report no more finished files, so the receiver sees the end.
    pub fn stop_reporting(&mut self) {
        self.cfg.notify = None;
    }

    fn report(&self, path: PathBuf, wanted: impl Fn(&FinishedFiles) -> bool) {
        if let Some(n) = self.cfg.notify.as_ref().filter(|n| wanted(n)) {
            // The receiver is gone only if uploads were abandoned.
            let _ = n.tx.send(path);
        }
    }

    fn journal_path(&self) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(JOURNAL_SUFFIX);
        PathBuf::from(name)
    }

    /// Write the request and response records of one fetch.
    pub fn write_exchange(&mut self, ex: Exchange<'_>) -> io::Result<()> {
        self.ensure_open()?;
        let mut file = self.file.take().expect("segment is open");
        let result = self.write_exchange_to(&mut file, ex);
        self.file = Some(file);
        result
    }

    fn write_exchange_to(&mut self, file: &mut File, ex: Exchange<'_>) -> io::Result<()> {
        let offset = file.seek(SeekFrom::End(0))?;
        let journal = self.journal_path();
        std::fs::write(&journal, format!("wpull-journal\noffset:{offset}\n"))?;

        let date = warc_date(&ex.date);
        let response_id = record_id();
        let mut common = vec![("WARC-Target-URI", ex.url.to_string()), ("WARC-Date", date)];
        if let Some(ip) = ex.ip {
            common.push(("WARC-IP-Address", ip.to_string()));
        }

        let mut req_headers = vec![
            ("WARC-Type", "request".to_string()),
            ("WARC-Record-ID", record_id()),
        ];
        req_headers.extend(common.iter().cloned());
        req_headers.push(("WARC-Concurrent-To", response_id.clone()));
        req_headers.push((
            "WARC-Block-Digest",
            format!("sha1:{}", sha1_b32(&sha1(ex.request))),
        ));
        req_headers.push((
            "Content-Type",
            "application/http;msgtype=request".to_string(),
        ));
        self.write_record(
            file,
            &req_headers,
            &mut &ex.request[..],
            ex.request.len() as u64,
        )?;

        let response_offset = file.seek(SeekFrom::End(0))?;
        let mut resp_headers = vec![
            ("WARC-Type", "response".to_string()),
            ("WARC-Record-ID", response_id.clone()),
        ];
        resp_headers.extend(common);
        resp_headers.push((
            "WARC-Block-Digest",
            format!("sha1:{}", sha1_b32(&ex.block_digest)),
        ));
        resp_headers.push((
            "WARC-Payload-Digest",
            format!("sha1:{}", sha1_b32(&ex.payload_digest)),
        ));
        resp_headers.push((
            "Content-Type",
            "application/http;msgtype=response".to_string(),
        ));
        ex.response.seek(SeekFrom::Start(0))?;
        self.write_record(file, &resp_headers, ex.response, ex.response_len)?;
        let end = file.seek(SeekFrom::End(0))?;
        std::fs::remove_file(&journal)?;

        if let Some(cdx) = &mut self.cdx {
            let filename = self.path.file_name().unwrap().to_string_lossy();
            let mime = if ex.mime.is_empty() {
                "-".to_string()
            } else {
                ex.mime.replace(' ', "")
            };
            let redirect = ex
                .redirect
                .map(|r| r.replace(' ', "%20"))
                .unwrap_or_else(|| "-".into());
            writeln!(
                cdx,
                "{} {} {} {} {} {} - {} {} {} {}",
                ex.url.replace(' ', "%20"),
                ex.date.format("%Y%m%d%H%M%S"),
                mime,
                ex.status,
                sha1_b32(&ex.payload_digest),
                redirect,
                end - response_offset,
                response_offset,
                filename,
                response_id.trim_start_matches('<').trim_end_matches('>'),
            )?;
            cdx.flush()?;
        }
        Ok(())
    }

    /// Close the last segment, write the meta WARC holding the crawl log, and
    /// move finished files if configured.
    pub fn finish(&mut self, log: Option<&Path>) -> io::Result<()> {
        self.close_segment()?;
        if let Some(log) = log.filter(|p| p.exists()) {
            let meta = self.meta_path();
            let mut f = OpenOptions::new().create(true).append(true).open(&meta)?;
            let filename = meta.file_name().unwrap().to_string_lossy().into_owned();
            let (headers, body) = self.warcinfo_block(&filename);
            self.write_record(&mut f, &headers, &mut &body[..], body.len() as u64)?;
            let data = std::fs::read(log)?;
            let headers = vec![
                ("WARC-Type", "resource".to_string()),
                ("WARC-Record-ID", record_id()),
                ("WARC-Date", warc_date(&Utc::now())),
                ("WARC-Target-URI", "urn:X-grab-site:log".to_string()),
                (
                    "WARC-Block-Digest",
                    format!("sha1:{}", sha1_b32(&sha1(&data))),
                ),
                ("Content-Type", "text/plain; charset=utf-8".to_string()),
            ];
            self.write_record(&mut f, &headers, &mut &data[..], data.len() as u64)?;
            f.sync_all()?;
            drop(f);
            let meta = match &self.cfg.move_to {
                Some(dir) => move_file(&meta, dir)?,
                None => meta,
            };
            self.report(meta, |n| n.meta);
        }
        if let Some(mut cdx) = self.cdx.take() {
            cdx.flush()?;
            let file = cdx.into_inner().map_err(|e| e.into_error())?;
            file.sync_all()?;
            drop(file);
            let cdx = match &self.cfg.move_to {
                Some(dir) => move_file(&self.cdx_path(), dir)?,
                None => self.cdx_path(),
            };
            self.report(cdx, |n| n.cdx);
        }
        self.stop_reporting();
        Ok(())
    }
}

fn read_journal_offset(journal: &Path) -> Result<u64, String> {
    let text = std::fs::read_to_string(journal).map_err(|e| e.to_string())?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("offset:") {
            return rest
                .trim()
                .parse()
                .map_err(|e| format!("{}: bad offset: {e}", journal.display()));
        }
    }
    Err(format!("{} has no offset line", journal.display()))
}

/// Undo the partial records left by a crawl that was killed while writing a WARC.
///
/// The journal's offset is the WARC's length before the interrupted records,
/// so truncating to it removes them. Returns the WARC files changed.
pub fn recover_journals(dir: &Path, warc_name: &str) -> Result<Vec<PathBuf>, String> {
    let mut journals: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with(warc_name) && name.ends_with(JOURNAL_SUFFIX)
        })
        .collect();
    journals.sort();
    let mut changed = Vec::new();
    for journal in journals {
        let offset = read_journal_offset(&journal)?;
        let name = journal.to_string_lossy();
        let warc = PathBuf::from(&name[..name.len() - JOURNAL_SUFFIX.len()]);
        if let Ok(meta) = std::fs::metadata(&warc) {
            if meta.len() > offset {
                let f = OpenOptions::new()
                    .write(true)
                    .open(&warc)
                    .map_err(|e| e.to_string())?;
                f.set_len(offset).map_err(|e| e.to_string())?;
                changed.push(warc);
            }
        }
        std::fs::remove_file(&journal).map_err(|e| e.to_string())?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::MultiGzDecoder;

    fn config(dir: &Path, max_size: u64) -> WarcConfig {
        WarcConfig {
            prefix: dir.join("crawl"),
            max_size,
            compress: true,
            cdx: true,
            move_to: None,
            warcinfo: vec![("software".into(), "test".into())],
            notify: None,
            taken_names: Vec::new(),
        }
    }

    fn write_one(w: &mut WarcWriter, dir: &Path, url: &str, body: &[u8]) {
        let resp_path = dir.join("resp");
        let raw = [
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n".as_slice(),
            body,
        ]
        .concat();
        std::fs::write(&resp_path, &raw).unwrap();
        let mut f = File::open(&resp_path).unwrap();
        w.write_exchange(Exchange {
            url,
            ip: Some("127.0.0.1".parse().unwrap()),
            date: Utc::now(),
            request: b"GET / HTTP/1.1\r\n\r\n",
            response: &mut f,
            response_len: raw.len() as u64,
            block_digest: sha1(&raw),
            payload_digest: sha1(body),
            status: 200,
            mime: "text/html",
            redirect: None,
        })
        .unwrap();
    }

    #[test]
    fn writes_records_cdx_and_rolls_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = WarcWriter::open(config(dir.path(), 1)).unwrap();
        write_one(&mut w, dir.path(), "http://e.com/a", b"first body");
        write_one(&mut w, dir.path(), "http://e.com/b", b"second body");
        w.finish(None).unwrap();
        let seg0 = dir.path().join("crawl-00000.warc.gz");
        let seg1 = dir.path().join("crawl-00001.warc.gz");
        let mut text = String::new();
        MultiGzDecoder::new(File::open(&seg0).unwrap())
            .read_to_string(&mut text)
            .unwrap();
        assert!(text.starts_with("WARC/1.0\r\nWARC-Type: warcinfo"));
        assert!(text.contains("WARC-Type: request"));
        assert!(text.contains("WARC-Target-URI: http://e.com/a"));
        assert!(text.contains("first body"));
        assert!(!text.contains("second body"));
        let mut text1 = String::new();
        MultiGzDecoder::new(File::open(&seg1).unwrap())
            .read_to_string(&mut text1)
            .unwrap();
        assert!(text1.contains("second body"));
        let cdx = std::fs::read_to_string(dir.path().join("crawl.cdx")).unwrap();
        let lines: Vec<&str> = cdx.lines().collect();
        assert_eq!(lines[0], " CDX a b m s k r M S V g u");
        assert!(lines[1].starts_with("http://e.com/a "));
        assert!(lines[1].contains(" crawl-00000.warc.gz "));
        // The CDX offset points at the response record.
        let fields: Vec<&str> = lines[1].split(' ').collect();
        let (len, off): (u64, u64) = (fields[7].parse().unwrap(), fields[8].parse().unwrap());
        let mut f = File::open(&seg0).unwrap();
        f.seek(SeekFrom::Start(off)).unwrap();
        let mut rec = String::new();
        MultiGzDecoder::new(f.take(len))
            .read_to_string(&mut rec)
            .unwrap();
        assert!(rec.contains("WARC-Type: response"), "{rec}");
        assert!(!dir.path().join("crawl-00000.warc.gz-wpullinc").exists());
    }

    #[test]
    fn reopening_continues_numbering() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = WarcWriter::open(config(dir.path(), 1 << 30)).unwrap();
        write_one(&mut w, dir.path(), "http://e.com/a", b"x");
        w.finish(None).unwrap();
        let mut w = WarcWriter::open(config(dir.path(), 1 << 30)).unwrap();
        write_one(&mut w, dir.path(), "http://e.com/b", b"y");
        w.finish(None).unwrap();
        assert!(dir.path().join("crawl-00001.warc.gz").exists());
        let cdx = std::fs::read_to_string(dir.path().join("crawl.cdx")).unwrap();
        assert_eq!(cdx.lines().count(), 3, "one header, two entries: {cdx}");
    }

    #[test]
    fn reports_finished_files_and_skips_taken_names() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let log = dir.path().join("log");
        std::fs::write(&log, "log text").unwrap();
        let mut cfg = config(dir.path(), 1);
        // crawl-00000 was uploaded and deleted in an earlier run.
        cfg.taken_names = vec!["crawl-00000.warc.gz".into()];
        cfg.notify = Some(FinishedFiles {
            tx,
            warc: true,
            meta: false,
            cdx: true,
        });
        let mut w = WarcWriter::open(cfg).unwrap();
        write_one(&mut w, dir.path(), "http://e.com/a", b"x");
        write_one(&mut w, dir.path(), "http://e.com/b", b"y");
        w.finish(Some(&log)).unwrap();
        drop(w);
        let mut got = Vec::new();
        while let Some(p) = rx.blocking_recv() {
            got.push(p.file_name().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(
            got,
            vec!["crawl-00001.warc.gz", "crawl-00002.warc.gz", "crawl.cdx"]
        );
        assert!(dir.path().join("crawl-meta.warc.gz").exists());
    }

    #[test]
    fn journal_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let warc = dir.path().join("crawl-00000.warc.gz");
        std::fs::write(&warc, b"0123456789partial").unwrap();
        std::fs::write(
            dir.path().join("crawl-00000.warc.gz-wpullinc"),
            "offset:10\n",
        )
        .unwrap();
        let changed = recover_journals(dir.path(), "crawl").unwrap();
        assert_eq!(changed, vec![warc.clone()]);
        assert_eq!(std::fs::read(&warc).unwrap(), b"0123456789");
        assert!(!dir.path().join("crawl-00000.warc.gz-wpullinc").exists());

        // An offset past the end only removes the journal.
        std::fs::write(
            dir.path().join("crawl-00000.warc.gz-wpullinc"),
            "offset:99\n",
        )
        .unwrap();
        assert!(recover_journals(dir.path(), "crawl").unwrap().is_empty());
        assert_eq!(std::fs::read(&warc).unwrap(), b"0123456789");

        // No journal leaves the WARC alone.
        assert!(recover_journals(dir.path(), "crawl").unwrap().is_empty());

        // A journal without an offset is an error.
        std::fs::write(dir.path().join("crawl-00000.warc.gz-wpullinc"), "garbage").unwrap();
        assert!(recover_journals(dir.path(), "crawl").is_err());
    }
}
