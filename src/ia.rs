//! Uploading finished WARC files to the Internet Archive (archive.org), the
//! way ArchiveBot does: each file is PUT into an item through archive.org's
//! S3-like API (<https://archive.org/developers/ias3.html>), authenticated
//! with the account's S3 access and secret keys.
//!
//! The keys come from, in order:
//!
//! 1. the file given with `--ia-config` (or `gs-ia-upload --config`);
//! 2. the `IA_ACCESS_KEY` and `IA_SECRET_KEY` environment variables;
//! 3. a login with `IA_EMAIL` and `IA_PASSWORD`, which fetches the keys;
//! 4. the config file of the `ia` command-line tool (`internetarchive`),
//!    which `gs-ia-upload login` also writes: `$IA_CONFIG_FILE`,
//!    `~/.config/internetarchive/ia.ini`, `~/.config/ia.ini` or `~/.ia`.
//!
//! Keys are never taken from the command line: grab-site records its command
//! line in every WARC.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use tokio::sync::mpsc;

pub const DEFAULT_S3_URL: &str = "https://s3.us.archive.org";
pub const DEFAULT_LOGIN_URL: &str = "https://archive.org/services/xauthn/?op=login";
/// The file in a crawl directory that lists the files uploaded so far.
pub const UPLOADED_FILE: &str = "ia_uploaded";
/// archive.org's limit on the length of an item identifier.
pub const MAX_IDENTIFIER_LEN: usize = 100;

/// The S3 endpoint; GRAB_SITE_IA_S3_URL overrides it (for testing).
pub fn s3_url() -> String {
    std::env::var("GRAB_SITE_IA_S3_URL").unwrap_or_else(|_| DEFAULT_S3_URL.to_string())
}

/// The login endpoint; GRAB_SITE_IA_LOGIN_URL overrides it (for testing).
pub fn login_url() -> String {
    std::env::var("GRAB_SITE_IA_LOGIN_URL").unwrap_or_else(|_| DEFAULT_LOGIN_URL.to_string())
}

/// An archive.org account's S3 keys.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access: String,
    pub secret: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("access", &self.access)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl Credentials {
    /// Check and trim a pair of keys.
    pub fn new(access: &str, secret: &str) -> Result<Credentials, String> {
        let (access, secret) = (access.trim(), secret.trim());
        if access.is_empty() || secret.is_empty() {
            return Err("the access key and secret key must not be empty".into());
        }
        let ok = |s: &str| s.chars().all(|c| c.is_ascii_graphic() && c != ':');
        if !ok(access) || !ok(secret) {
            return Err("the access key and secret key must be printable ASCII without ':'".into());
        }
        Ok(Credentials {
            access: access.to_string(),
            secret: secret.to_string(),
        })
    }

    fn authorization(&self) -> String {
        format!("LOW {}:{}", self.access, self.secret)
    }
}

fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn xdg_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")))
}

/// The config files the `ia` tool reads, in the order it reads them.
pub fn config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(p) = std::env::var_os("IA_CONFIG_FILE").filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(p));
    }
    if let Some(dir) = xdg_config_dir() {
        paths.push(dir.join("internetarchive").join("ia.ini"));
        paths.push(dir.join("ia.ini"));
    }
    if let Some(home) = home_dir() {
        paths.push(home.join(".ia"));
    }
    paths
}

/// Where `gs-ia-upload login` saves keys when no file is named: the first
/// existing config file, or else where `ia configure` would write one.
pub fn default_config_path() -> Option<PathBuf> {
    let paths = config_paths();
    paths
        .iter()
        .find(|p| p.is_file())
        .or_else(|| paths.first())
        .cloned()
}

/// Read the keys from the `[s3]` section of an ia.ini file.
pub fn parse_config(text: &str) -> Option<Credentials> {
    let mut in_s3 = false;
    let (mut access, mut secret) = (None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_s3 = line[1..line.len() - 1].trim().eq_ignore_ascii_case("s3");
            continue;
        }
        if !in_s3 {
            continue;
        }
        let Some((key, value)) = line.split_once(['=', ':']) else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "access" => access = Some(value.trim().to_string()),
            "secret" => secret = Some(value.trim().to_string()),
            _ => {}
        }
    }
    Credentials::new(&access?, &secret?).ok()
}

/// Put creds into the `[s3]` section of an ia.ini file's text, keeping
/// everything else in it.
pub fn update_config(text: &str, creds: &Credentials) -> String {
    let mut out = Vec::new();
    let mut in_s3 = false;
    let mut found_s3 = false;
    let new_lines = [
        format!("access = {}", creds.access),
        format!("secret = {}", creds.secret),
    ];
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_s3 = trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case("s3");
            out.push(line.to_string());
            if in_s3 && !found_s3 {
                found_s3 = true;
                out.extend(new_lines.iter().cloned());
            }
            continue;
        }
        if in_s3 {
            let key = trimmed
                .split_once(['=', ':'])
                .map(|(k, _)| k.trim().to_ascii_lowercase());
            if matches!(key.as_deref(), Some("access" | "secret")) {
                continue;
            }
        }
        out.push(line.to_string());
    }
    if !found_s3 {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push("[s3]".to_string());
        out.extend(new_lines.iter().cloned());
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// Save creds to the ia.ini file at path, readable only by its owner.
pub fn save_config(path: &Path, creds: &Credentials) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let old = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let text = update_config(&old, creds);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    std::io::Write::write_all(&mut f, text.as_bytes())
}

fn read_config(path: &Path) -> Result<Credentials, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse_config(&text).ok_or_else(|| {
        format!(
            "{} has no [s3] section with access and secret keys",
            path.display()
        )
    })
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Find the S3 keys, as described in the module documentation.
pub async fn resolve_credentials(config: Option<&Path>) -> Result<Credentials, String> {
    if let Some(path) = config {
        return read_config(path);
    }
    match (env_nonempty("IA_ACCESS_KEY"), env_nonempty("IA_SECRET_KEY")) {
        (Some(a), Some(s)) => {
            return Credentials::new(&a, &s)
                .map_err(|e| format!("IA_ACCESS_KEY/IA_SECRET_KEY: {e}"));
        }
        (None, None) => {}
        _ => return Err("set both IA_ACCESS_KEY and IA_SECRET_KEY, or neither".into()),
    }
    match (env_nonempty("IA_EMAIL"), std::env::var("IA_PASSWORD").ok()) {
        (Some(email), Some(password)) if !password.is_empty() => {
            return login(&login_url(), &email, &password).await;
        }
        (None, None) => {}
        _ => return Err("set both IA_EMAIL and IA_PASSWORD, or neither".into()),
    }
    for path in config_paths() {
        if path.is_file() {
            return read_config(&path);
        }
    }
    Err(
        "no archive.org credentials found. Run `gs-ia-upload login` to save your keys, \
         set IA_ACCESS_KEY and IA_SECRET_KEY (from https://archive.org/account/s3.php), \
         or set IA_EMAIL and IA_PASSWORD"
            .into(),
    )
}

/// Where [`resolve_credentials`] would find keys (with no config file named),
/// found without logging in: Ok(a description of the place), or Err(why none
/// will be found).
pub fn credentials_source() -> Result<String, String> {
    match (env_nonempty("IA_ACCESS_KEY"), env_nonempty("IA_SECRET_KEY")) {
        (Some(_), Some(_)) => return Ok("IA_ACCESS_KEY and IA_SECRET_KEY".into()),
        (None, None) => {}
        _ => return Err("only one of IA_ACCESS_KEY and IA_SECRET_KEY is set".into()),
    }
    match (env_nonempty("IA_EMAIL"), std::env::var("IA_PASSWORD").ok()) {
        (Some(_), Some(p)) if !p.is_empty() => {
            return Ok("IA_EMAIL and IA_PASSWORD (a login for each crawl)".into());
        }
        (None, None) => {}
        _ => return Err("only one of IA_EMAIL and IA_PASSWORD is set".into()),
    }
    match config_paths().into_iter().find(|p| p.is_file()) {
        Some(path) => read_config(&path).map(|_| path.display().to_string()),
        None => Err("no archive.org keys found".into()),
    }
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!(
            "grab-site/{} (+https://github.com/goodvids56/grab-site-rust)",
            crate::VERSION
        ))
        .connect_timeout(Duration::from_secs(60))
        .read_timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| format!("cannot set up HTTPS: {e}"))
}

/// Interpret the JSON answer of archive.org's login service.
pub fn parse_login_response(body: &str) -> Result<Credentials, String> {
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|_| "archive.org login returned something that is not JSON".to_string())?;
    if v["success"].as_bool() == Some(true) {
        let s3 = &v["values"]["s3"];
        if let (Some(a), Some(s)) = (s3["access"].as_str(), s3["secret"].as_str()) {
            return Credentials::new(a, s).map_err(|e| format!("archive.org login: {e}"));
        }
        return Err("archive.org login succeeded but returned no S3 keys".into());
    }
    let reason = v["values"]["reason"]
        .as_str()
        .or_else(|| v["error"].as_str())
        .unwrap_or("unknown reason");
    Err(match reason {
        "account_not_found" => "archive.org login failed: no account has that email address".into(),
        "account_bad_password" => "archive.org login failed: wrong password".into(),
        r => format!("archive.org login failed: {r}"),
    })
}

/// Log in to archive.org with an email address and password, and return the
/// account's S3 keys.
pub async fn login(url: &str, email: &str, password: &str) -> Result<Credentials, String> {
    let client = http_client()?;
    let response = client
        .post(url)
        .form(&[("email", email), ("password", password)])
        .send()
        .await
        .map_err(|e| format!("cannot reach archive.org to log in: {e}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| format!("archive.org login: {e}"))?;
    match parse_login_response(&body) {
        Err(_) if !status.is_success() && !body.trim_start().starts_with('{') => {
            Err(format!("archive.org login failed: HTTP status {status}"))
        }
        r => r,
    }
}

/// Check an item identifier against archive.org's rules.
pub fn check_identifier(id: &str) -> Result<(), String> {
    let valid_chars = id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if id.is_empty()
        || id.len() > MAX_IDENTIFIER_LEN
        || !valid_chars
        || !id.starts_with(|c: char| c.is_ascii_alphanumeric())
    {
        return Err(format!(
            "archive.org item identifier {id:?} must be 1 to {MAX_IDENTIFIER_LEN} letters, digits, '-', '_' and '.', starting with a letter or digit"
        ));
    }
    Ok(())
}

/// The project page and version, recorded as every item's "scanner".
pub const SCANNER: &str = concat!(
    "https://github.com/goodvids56/grab-site-rust (grab site rust) ",
    env!("CARGO_PKG_VERSION")
);
/// The collection new items go into unless --ia-collection is given.
pub const DEFAULT_COLLECTION: &str = "opensource_media";
pub const DEFAULT_ITEM: &str = "webcrawl-{domain}-{datetime}";
pub const DEFAULT_TITLE: &str = "Web Crawl {domain} {date} {time}";
pub const DEFAULT_DESCRIPTION: &str = "Web crawl of {url} on {date} {time}";
pub const DEFAULT_SUBJECTS: [&str; 2] = ["Web Crawl", "{domain}"];
/// The file in a crawl directory that remembers the item, so a resumed
/// crawl uploads into the same one.
pub const ITEM_FILE: &str = "ia_item";

/// Values for the placeholders in the --ia-* options.
#[derive(Clone, Debug, Default)]
pub struct ItemVars {
    /// The start URL (for --input-file crawls, the list's URL).
    pub url: String,
    /// When the crawl started.
    pub started: chrono::DateTime<chrono::Utc>,
    pub id: String,
    pub warc_name: String,
}

const PLACEHOLDERS: &str =
    "{url}, {domain}, {date}, {time}, {datetime}, {id}, {id8} or {warc_name}";

impl ItemVars {
    /// The start URL's host name; for a list of URLs in a local file, the
    /// file's name.
    pub fn domain(&self) -> String {
        match url::Url::parse(&self.url) {
            Ok(u) => match u.host_str() {
                Some(h) if !h.is_empty() => h.to_string(),
                _ => u
                    .path_segments()
                    .and_then(|mut s| s.next_back().map(String::from))
                    .unwrap_or_default(),
            },
            Err(_) => String::new(),
        }
    }

    fn get(&self, name: &str) -> Option<String> {
        Some(match name {
            "url" => self.url.clone(),
            "domain" | "host" => self.domain(),
            "date" => self.started.format("%Y-%m-%d").to_string(),
            "time" => self.started.format("%H:%M:%S").to_string(),
            "datetime" => self.started.format("%Y%m%d%H%M%S").to_string(),
            "id" => self.id.clone(),
            "id8" => self.id.chars().take(8).collect(),
            "warc_name" => self.warc_name.clone(),
            _ => return None,
        })
    }
}

/// Replace the {placeholders} in template.
pub fn render(template: &str, vars: &ItemVars) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after
            .find('}')
            .ok_or_else(|| format!("{template:?} has a '{{' without a '}}'"))?;
        let name = &after[..end];
        let value = vars.get(name).ok_or_else(|| {
            format!("{template:?} has the unknown placeholder {{{name}}}; use {PLACEHOLDERS}")
        })?;
        out.push_str(&value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn identifier_chars(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// The default item, "webcrawl-{domain}-{datetime}", with the domain cut
/// short if the whole would be longer than archive.org allows.
pub fn default_identifier(vars: &ItemVars) -> String {
    let datetime = vars.get("datetime").unwrap_or_default();
    let domain = identifier_chars(&vars.domain());
    let room = MAX_IDENTIFIER_LEN - "webcrawl-".len() - 1 - datetime.len();
    let domain = domain
        .get(..room.min(domain.len()))
        .unwrap_or_default()
        .trim_matches(['-', '.', '_']);
    if domain.is_empty() {
        format!("webcrawl-{datetime}")
    } else {
        format!("webcrawl-{domain}-{datetime}")
    }
}

/// The item identifier from an --ia-item template (default
/// "webcrawl-{domain}-{datetime}"), with characters identifiers can't hold
/// made '-'.
pub fn item_identifier(template: Option<&str>, vars: &ItemVars) -> Result<String, String> {
    let Some(template) = template else {
        return Ok(default_identifier(vars));
    };
    let id = identifier_chars(&render(template, vars)?);
    check_identifier(&id)?;
    Ok(id)
}

/// The metadata a new item gets from the --ia-* options, with defaults for
/// the media type, collection, title, description, date, subjects and
/// scanner.  Placeholders are filled in everywhere but in --ia-mediatype and
/// --ia-collection.
pub fn item_metadata(
    ia: &crate::cli::IaArgs,
    vars: &ItemVars,
) -> Result<Vec<(String, String)>, String> {
    let mut meta = vec![(
        "mediatype".to_string(),
        ia.mediatype.clone().unwrap_or_else(|| "web".into()),
    )];
    if ia.collection.is_empty() {
        meta.push(("collection".into(), DEFAULT_COLLECTION.into()));
    }
    for c in &ia.collection {
        meta.push(("collection".into(), c.clone()));
    }
    let title = ia.title.as_deref().unwrap_or(DEFAULT_TITLE);
    meta.push(("title".into(), render(title, vars)?));
    let description = ia.description.as_deref().unwrap_or(DEFAULT_DESCRIPTION);
    meta.push(("description".into(), render(description, vars)?));
    meta.push(("date".into(), vars.get("date").unwrap_or_default()));
    let subjects: Vec<&str> = if ia.subject.is_empty() {
        DEFAULT_SUBJECTS.to_vec()
    } else {
        ia.subject.iter().map(String::as_str).collect()
    };
    for s in subjects {
        let s = render(s, vars)?;
        if !meta.iter().any(|(k, v)| k == "subject" && *v == s) {
            meta.push(("subject".into(), s));
        }
    }
    meta.push(("scanner".into(), SCANNER.into()));
    // --ia-meta replaces the defaults above for the keys it names.
    meta.retain(|(k, _)| !ia.meta.iter().any(|(mk, _)| mk == k));
    for (k, v) in &ia.meta {
        meta.push((k.clone(), render(v, vars)?));
    }
    meta.retain(|(_, v)| !v.trim().is_empty());
    Ok(meta)
}

/// Upload settings from the --ia-* options.
pub fn upload_options(
    ia: &crate::cli::IaArgs,
    item: String,
    meta: Vec<(String, String)>,
) -> UploadOptions {
    let mut options = UploadOptions::new(item);
    options.meta = meta;
    options.derive = !ia.no_derive;
    options.delete_after = ia.delete_after_upload;
    if let Some(tries) = ia.tries {
        options.tries = tries;
    }
    options
}

/// Parse a "KEY:VALUE" metadata option.
pub fn parse_meta(arg: &str) -> Result<(String, String), String> {
    let (key, value) = arg
        .split_once(':')
        .ok_or_else(|| format!("metadata {arg:?} must look like KEY:VALUE"))?;
    let key = key.trim().to_ascii_lowercase();
    let valid = key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'));
    if !valid {
        return Err(format!(
            "metadata key {key:?} must be letters, digits, '-' and '_', starting with a letter"
        ));
    }
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("metadata {arg:?} has an empty value"));
    }
    Ok((key, value.to_string()))
}

/// Characters that may appear unencoded in an archive.org metadata header.
const META_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// The x-archive-meta-* headers that set metadata when an item is created.
/// A key given more than once becomes x-archive-meta01-KEY, -meta02-, ...
pub fn meta_headers(meta: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut keys: Vec<&str> = Vec::new();
    for (k, _) in meta {
        if !keys.contains(&k.as_str()) {
            keys.push(k);
        }
    }
    for key in keys {
        let values: Vec<&str> = meta
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect();
        // Header names can't hold '_'; archive.org reads "--" as '_'.
        let header_key = key.replace('_', "--");
        for (i, value) in values.iter().enumerate() {
            let name = if values.len() == 1 {
                format!("x-archive-meta-{header_key}")
            } else {
                format!("x-archive-meta{:02}-{header_key}", i + 1)
            };
            let plain = value.chars().all(|c| matches!(c, ' '..='~'));
            let value = if plain {
                value.to_string()
            } else {
                format!("uri({})", utf8_percent_encode(value, META_ESCAPE))
            };
            out.push((name, value));
        }
    }
    out
}

/// What to upload to and how.
#[derive(Clone, Debug)]
pub struct UploadOptions {
    /// The S3 endpoint, normally [`DEFAULT_S3_URL`].
    pub endpoint: String,
    pub item: String,
    /// Metadata for the item, set when the first upload creates it.
    pub meta: Vec<(String, String)>,
    /// Ask archive.org to derive the item (index the WARCs) after the last
    /// upload (the default).
    pub derive: bool,
    /// Delete each local file once it is uploaded.
    pub delete_after: bool,
    /// How many times to try each file before giving up.
    pub tries: u32,
    /// The wait before the first retry; it doubles each time, up to 10 minutes.
    pub retry_wait: Duration,
}

impl UploadOptions {
    pub fn new(item: String) -> UploadOptions {
        UploadOptions {
            endpoint: s3_url(),
            item,
            meta: Vec::new(),
            derive: true,
            delete_after: false,
            tries: 10,
            retry_wait: Duration::from_secs(30),
        }
    }
}

pub struct Uploader {
    client: reqwest::Client,
    creds: Credentials,
    pub options: UploadOptions,
}

impl std::fmt::Debug for Uploader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Uploader")
            .field("creds", &self.creds)
            .field("options", &self.options)
            .finish()
    }
}

enum Failure {
    /// Worth trying again later.
    Retry(String),
    /// Trying again will not help.
    Fatal(String),
}

/// The Code and Message of an S3 XML error, or the start of another body.
fn error_summary(body: &str) -> String {
    let tag = |name: &str| {
        let start = body.find(&format!("<{name}>"))? + name.len() + 2;
        let end = body[start..].find(&format!("</{name}>"))? + start;
        Some(body[start..end].trim().to_string())
    };
    match (tag("Code"), tag("Message")) {
        (Some(c), Some(m)) => format!("{c}: {m}"),
        (Some(c), None) => c,
        (None, Some(m)) => m,
        (None, None) => body.trim().chars().take(300).collect(),
    }
}

fn md5_base64(path: &Path) -> std::io::Result<String> {
    use md5::Digest;
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut hasher = md5::Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(data_encoding::BASE64.encode(&hasher.finalize()))
}

impl Uploader {
    pub fn new(creds: Credentials, options: UploadOptions) -> Result<Uploader, String> {
        check_identifier(&options.item)?;
        Ok(Uploader {
            client: http_client()?,
            creds,
            options,
        })
    }

    /// The item's page on archive.org.
    pub fn details_url(&self) -> String {
        format!("https://archive.org/details/{}", self.options.item)
    }

    fn file_url(&self, name: &str) -> Result<url::Url, String> {
        let mut url = url::Url::parse(&self.options.endpoint)
            .map_err(|e| format!("bad S3 endpoint {:?}: {e}", self.options.endpoint))?;
        url.path_segments_mut()
            .map_err(|_| format!("bad S3 endpoint {:?}", self.options.endpoint))?
            .pop_if_empty()
            .push(&self.options.item)
            .push(name);
        Ok(url)
    }

    /// Upload one file into the item, trying again after network errors and
    /// archive.org's "slow down" answers. Deletes the file afterwards if
    /// delete_after is set.
    pub async fn upload(&self, path: &Path, derive: bool) -> Result<(), String> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("{} has no usable file name", path.display()))?
            .to_string();
        let url = self.file_url(&name)?;
        let size = std::fs::metadata(path)
            .map_err(|e| format!("cannot upload {}: {e}", path.display()))?
            .len();
        let md5 = {
            let owned = path.to_path_buf();
            tokio::task::spawn_blocking(move || md5_base64(&owned))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?
        };
        log::info!(
            "Uploading {name} ({size} bytes) to archive.org item {}",
            self.options.item
        );
        let mut wait = self.options.retry_wait;
        let tries = self.options.tries.max(1);
        for attempt in 1..=tries {
            let started = Instant::now();
            match self.put(&url, path, size, &md5, derive).await {
                Ok(()) => {
                    let secs = started.elapsed().as_secs_f64().max(0.001);
                    log::info!(
                        "Uploaded {name} to {} in {secs:.1}s ({:.2} MB/s)",
                        self.details_url(),
                        size as f64 / secs / 1e6
                    );
                    if self.options.delete_after {
                        if let Err(e) = std::fs::remove_file(path) {
                            log::warn!("Cannot delete {} after uploading it: {e}", path.display());
                        }
                    }
                    return Ok(());
                }
                Err(Failure::Fatal(e)) => return Err(format!("cannot upload {name}: {e}")),
                Err(Failure::Retry(e)) if attempt < tries => {
                    log::warn!(
                        "Upload of {name} failed ({e}); trying again in {}s (try {attempt} of {tries})",
                        wait.as_secs()
                    );
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(Duration::from_secs(600));
                }
                Err(Failure::Retry(e)) => {
                    return Err(format!("cannot upload {name} after {tries} tries: {e}"));
                }
            }
        }
        unreachable!("the loop returns on the last try")
    }

    async fn put(
        &self,
        url: &url::Url,
        path: &Path,
        size: u64,
        md5: &str,
        derive: bool,
    ) -> Result<(), Failure> {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|e| Failure::Fatal(format!("cannot open {}: {e}", path.display())))?;
        let body =
            reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::with_capacity(file, 1 << 18));
        let mut request = self
            .client
            .put(url.clone())
            .header("authorization", self.creds.authorization())
            .header("content-length", size)
            .header("content-md5", md5)
            .header("x-archive-auto-make-bucket", "1")
            .header("x-archive-queue-derive", if derive { "1" } else { "0" })
            .header("x-archive-size-hint", size);
        for (k, v) in meta_headers(&self.options.meta) {
            request = request.header(k, v);
        }
        let response = request
            .body(body)
            .send()
            .await
            .map_err(|e| Failure::Retry(e.to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        let message = format!("HTTP status {status}: {}", error_summary(&body));
        let slow_down = body.contains("SlowDown") || body.contains("RequestTimeout");
        if status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 408 || slow_down
        {
            Err(Failure::Retry(message))
        } else {
            Err(Failure::Fatal(match status.as_u16() {
                401 | 403 => format!(
                    "{message} (check your archive.org keys, and that item {} is yours)",
                    self.options.item
                ),
                _ => message,
            }))
        }
    }
}

/// A background task that uploads files one at a time, in the order they
/// are sent, and records each upload in a file (one name per line).
pub struct UploadQueue {
    tx: Option<mpsc::UnboundedSender<PathBuf>>,
    task: tokio::task::JoinHandle<Vec<PathBuf>>,
}

/// The names recorded in a crawl directory's list of uploaded files.
pub fn read_uploaded(record: &Path) -> Vec<String> {
    std::fs::read_to_string(record)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

async fn upload_and_record(
    uploader: &Uploader,
    record: Option<&Path>,
    path: PathBuf,
    failed: &mut Vec<PathBuf>,
) {
    let derive = uploader.options.derive && path.extension().is_some_and(|e| e == "cdx");
    match uploader.upload(&path, derive).await {
        Ok(()) => {
            if let (Some(record), Some(name)) = (record, path.file_name()) {
                let line = format!("{}\n", name.to_string_lossy());
                let written = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(record)
                    .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
                if let Err(e) = written {
                    log::warn!("Cannot record the upload in {}: {e}", record.display());
                }
            }
        }
        Err(e) => {
            log::error!("{e}");
            failed.push(path);
        }
    }
}

impl UploadQueue {
    /// Start the queue. With hold, nothing is uploaded until [`finish`] is
    /// called. Unless uploader.options.derive is off, the item is derived after the
    /// upload of a file whose name ends with ".cdx" (the last file of a crawl).
    ///
    /// [`finish`]: UploadQueue::finish
    pub fn start(uploader: Arc<Uploader>, record: Option<PathBuf>, hold: bool) -> UploadQueue {
        let (tx, mut rx) = mpsc::unbounded_channel::<PathBuf>();
        let task = tokio::spawn(async move {
            let mut held = Vec::new();
            let mut failed = Vec::new();
            while let Some(path) = rx.recv().await {
                if hold {
                    log::info!("{} will be uploaded when the crawl is over", path.display());
                    held.push(path);
                } else {
                    upload_and_record(&uploader, record.as_deref(), path, &mut failed).await;
                }
            }
            for path in held {
                upload_and_record(&uploader, record.as_deref(), path, &mut failed).await;
            }
            failed
        });
        UploadQueue { tx: Some(tx), task }
    }

    /// A handle for adding files to the queue.
    pub fn sender(&self) -> mpsc::UnboundedSender<PathBuf> {
        self.tx.clone().expect("queue is open")
    }

    /// Stop taking files and wait for the queued ones to be uploaded. Returns
    /// the files that could not be uploaded. Every sender must be dropped.
    pub async fn finish(mut self) -> Vec<PathBuf> {
        self.tx = None;
        self.task.await.unwrap_or_default()
    }

    /// Stop now, abandoning uploads that have not finished.
    pub fn abort(self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn identifiers() {
        assert!(check_identifier("grab-site_example.com-2026-01-02-abcdef12").is_ok());
        for bad in ["", "-x", "a b", "a/b", "é", &"a".repeat(101)] {
            assert!(check_identifier(bad).is_err(), "{bad:?}");
        }
        let vars = |url: &str| ItemVars {
            url: url.into(),
            started: chrono::DateTime::parse_from_rfc3339("2026-12-10T14:03:22Z")
                .unwrap()
                .to_utc(),
            ..Default::default()
        };
        assert_eq!(
            default_identifier(&vars("https://www.example.com/a?b")),
            "webcrawl-www.example.com-20261210140322"
        );
        assert_eq!(
            default_identifier(&vars("file:///home/me/list.txt")),
            "webcrawl-list.txt-20261210140322"
        );
        assert_eq!(
            default_identifier(&vars("not a url")),
            "webcrawl-20261210140322"
        );
        let long = format!("https://{}.example.com/", "x".repeat(150));
        let id = default_identifier(&vars(&long));
        assert_eq!(id.len(), MAX_IDENTIFIER_LEN);
        assert!(id.starts_with("webcrawl-xxx") && id.ends_with("x-20261210140322"));
        assert!(check_identifier(&id).is_ok());
    }

    #[test]
    fn config_files() {
        let text = "# comment\n[general]\nscreenname = me\n\n[s3]\naccess = AK\nsecret: SK\n\n[cookies]\nx = y\n";
        assert_eq!(
            parse_config(text),
            Some(Credentials::new("AK", "SK").unwrap())
        );
        assert_eq!(parse_config("[general]\naccess = AK\nsecret = SK\n"), None);
        assert_eq!(parse_config("[s3]\naccess = AK\n"), None);

        let creds = Credentials::new("NEW", "KEY").unwrap();
        let updated = update_config(text, &creds);
        assert_eq!(parse_config(&updated), Some(creds.clone()));
        assert!(updated.contains("screenname = me") && updated.contains("[cookies]\nx = y"));
        assert_eq!(updated.matches("access").count(), 1);
        assert_eq!(
            update_config("", &creds),
            "[s3]\naccess = NEW\nsecret = KEY\n"
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("ia.ini");
        save_config(&path, &creds).unwrap();
        assert_eq!(read_config(&path).unwrap(), creds);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn secrets_are_not_printed() {
        let creds = Credentials::new("AK", "SUPERSECRET").unwrap();
        assert!(!format!("{creds:?}").contains("SUPERSECRET"));
        let up = Uploader::new(creds, UploadOptions::new("item1".into())).unwrap();
        assert!(!format!("{up:?}").contains("SUPERSECRET"));
    }

    #[test]
    fn login_responses() {
        let ok =
            r#"{"success":true,"values":{"s3":{"access":"AK","secret":"SK"},"screenname":"me"}}"#;
        assert_eq!(
            parse_login_response(ok).unwrap(),
            Credentials::new("AK", "SK").unwrap()
        );
        let bad = r#"{"success":false,"values":{"reason":"account_bad_password"}}"#;
        assert!(
            parse_login_response(bad)
                .unwrap_err()
                .contains("wrong password")
        );
        assert!(parse_login_response("<html>").is_err());
    }

    #[test]
    fn metadata() {
        assert_eq!(
            parse_meta("Subject: web crawl ").unwrap(),
            ("subject".into(), "web crawl".into())
        );
        assert!(parse_meta("nocolon").is_err());
        assert!(parse_meta("1x:y").is_err());
        assert!(parse_meta("a b:y").is_err());
        assert!(parse_meta("x:").is_err());
        let meta = vec![
            ("mediatype".to_string(), "web".to_string()),
            ("subject".to_string(), "a".to_string()),
            ("subject".to_string(), "b".to_string()),
            ("original_url".to_string(), "http://e.com/ü".to_string()),
        ];
        assert_eq!(
            meta_headers(&meta),
            vec![
                ("x-archive-meta-mediatype".into(), "web".into()),
                ("x-archive-meta01-subject".into(), "a".into()),
                ("x-archive-meta02-subject".into(), "b".into()),
                (
                    "x-archive-meta-original--url".into(),
                    "uri(http%3A%2F%2Fe.com%2F%C3%BC)".into()
                ),
            ]
        );
    }

    #[test]
    fn templates_and_item_metadata() {
        let vars = ItemVars {
            url: "https://www.example.com/a b".into(),
            started: chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
                .unwrap()
                .to_utc(),
            id: "0123456789abcdef".into(),
            warc_name: "www.example.com-a-b-2026-01-02-01234567".into(),
        };
        assert_eq!(
            render("{domain} {host} {date} {time} {datetime} {id8} {id}", &vars).unwrap(),
            "www.example.com www.example.com 2026-01-02 03:04:05 20260102030405 01234567 0123456789abcdef"
        );
        assert!(render("{nope}", &vars).is_err());
        assert!(render("x{", &vars).is_err());
        assert_eq!(
            item_identifier(Some("my crawl_{domain}_{date}"), &vars).unwrap(),
            "my-crawl_www.example.com_2026-01-02"
        );
        assert_eq!(
            item_identifier(None, &vars).unwrap(),
            "webcrawl-www.example.com-20260102030405"
        );
        assert!(item_identifier(Some("{url}{url}{url}{url}"), &vars).is_err());

        let get = |meta: &[(String, String)], k: &str| -> Vec<String> {
            meta.iter()
                .filter(|(mk, _)| mk == k)
                .map(|(_, v)| v.clone())
                .collect()
        };
        let defaults = item_metadata(&Default::default(), &vars).unwrap();
        assert_eq!(get(&defaults, "mediatype"), ["web"]);
        assert_eq!(get(&defaults, "collection"), ["opensource_media"]);
        assert_eq!(
            get(&defaults, "title"),
            ["Web Crawl www.example.com 2026-01-02 03:04:05"]
        );
        assert_eq!(
            get(&defaults, "description"),
            ["Web crawl of https://www.example.com/a b on 2026-01-02 03:04:05"]
        );
        assert_eq!(get(&defaults, "date"), ["2026-01-02"]);
        assert_eq!(get(&defaults, "subject"), ["Web Crawl", "www.example.com"]);
        assert_eq!(
            get(&defaults, "scanner"),
            [format!(
                "https://github.com/goodvids56/grab-site-rust (grab site rust) {}",
                env!("CARGO_PKG_VERSION")
            )]
        );

        let ia = crate::cli::IaArgs {
            collection: vec!["c1".into(), "c2".into()],
            title: Some("Crawl of {domain}".into()),
            subject: vec!["s".into(), "{domain}".into()],
            meta: vec![
                ("mediatype".into(), "data".into()),
                ("language".into(), "eng".into()),
                ("source".into(), "{url}".into()),
            ],
            ..Default::default()
        };
        let meta = item_metadata(&ia, &vars).unwrap();
        assert_eq!(get(&meta, "mediatype"), ["data"]);
        assert_eq!(get(&meta, "collection"), ["c1", "c2"]);
        assert_eq!(get(&meta, "title"), ["Crawl of www.example.com"]);
        assert_eq!(get(&meta, "subject"), ["s", "www.example.com"]);
        assert_eq!(get(&meta, "language"), ["eng"]);
        assert_eq!(get(&meta, "source"), ["https://www.example.com/a b"]);
    }

    #[derive(Clone, Debug)]
    struct Put {
        path: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    type FakeState = (Arc<Mutex<Vec<Put>>>, Arc<Mutex<usize>>);

    /// A fake S3 endpoint that fails the first `fail_first` PUTs with 503.
    async fn fake_s3(fail_first: usize) -> (String, Arc<Mutex<Vec<Put>>>) {
        use axum::extract::{Request, State};
        let puts: Arc<Mutex<Vec<Put>>> = Arc::default();
        let failures = Arc::new(Mutex::new(fail_first));
        let state = (puts.clone(), failures);
        let app = axum::Router::new()
            .fallback(
                |State((puts, failures)): State<FakeState>,
                 req: Request| async move {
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
                    {
                        let mut f = failures.lock().unwrap();
                        if *f > 0 {
                            *f -= 1;
                            return (
                                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                "<Error><Code>SlowDown</Code><Message>Please reduce your request rate.</Message></Error>",
                            );
                        }
                    }
                    puts.lock().unwrap().push(Put {
                        path,
                        headers,
                        body,
                    });
                    (axum::http::StatusCode::OK, "")
                },
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{addr}"), puts)
    }

    fn header<'a>(put: &'a Put, name: &str) -> Option<&'a str> {
        put.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    #[tokio::test]
    async fn uploads_with_retries_and_queue() {
        let (endpoint, puts) = fake_s3(1).await;
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("x-00000.warc.gz");
        let b = dir.path().join("x.cdx");
        std::fs::write(&a, b"warc data").unwrap();
        std::fs::write(&b, b"cdx data").unwrap();
        let expected_md5 = md5_base64(&a).unwrap();
        let mut opts = UploadOptions::new("my-item".into());
        opts.endpoint = endpoint;
        opts.retry_wait = Duration::from_millis(10);
        opts.delete_after = true;
        opts.meta = vec![("title".into(), "A crawl".into())];
        let up = Arc::new(Uploader::new(Credentials::new("AK", "SK").unwrap(), opts).unwrap());
        let record = dir.path().join(UPLOADED_FILE);
        let queue = UploadQueue::start(up, Some(record.clone()), false);
        let tx = queue.sender();
        tx.send(a.clone()).unwrap();
        tx.send(b.clone()).unwrap();
        drop(tx);
        assert!(queue.finish().await.is_empty());

        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 2);
        assert_eq!(puts[0].path, "/my-item/x-00000.warc.gz");
        assert_eq!(puts[0].body, b"warc data");
        assert_eq!(header(&puts[0], "authorization"), Some("LOW AK:SK"));
        assert_eq!(header(&puts[0], "content-length"), Some("9"));
        assert_eq!(header(&puts[0], "transfer-encoding"), None);
        assert_eq!(header(&puts[0], "x-archive-auto-make-bucket"), Some("1"));
        assert_eq!(header(&puts[0], "x-archive-queue-derive"), Some("0"));
        assert_eq!(header(&puts[0], "x-archive-meta-title"), Some("A crawl"));
        assert_eq!(header(&puts[0], "content-md5"), Some(expected_md5.as_str()));
        assert_eq!(puts[1].path, "/my-item/x.cdx");
        assert_eq!(header(&puts[1], "x-archive-queue-derive"), Some("1"));
        assert!(!a.exists() && !b.exists(), "deleted after upload");
        assert_eq!(read_uploaded(&record), vec!["x-00000.warc.gz", "x.cdx"]);
    }

    #[tokio::test]
    async fn content_md5_matches_and_permanent_errors_stop() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("f.warc.gz");
        std::fs::write(&a, b"hello").unwrap();
        // md5("hello") = 5d41402abc4b2a76b9719d911017c592
        assert_eq!(md5_base64(&a).unwrap(), "XUFAKrxLKna5cZ2REBfFkg==");

        // Take the request's body: closing a connection with unread data
        // resets it, and Windows then drops the answer it already received.
        let app = axum::Router::new().fallback(|_body: axum::body::Bytes| async {
            (
                axum::http::StatusCode::FORBIDDEN,
                "<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>",
            )
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let mut opts = UploadOptions::new("item".into());
        opts.endpoint = format!("http://{addr}/");
        opts.retry_wait = Duration::from_secs(3600);
        let up = Uploader::new(Credentials::new("AK", "SK").unwrap(), opts).unwrap();
        let err = tokio::time::timeout(Duration::from_secs(60), up.upload(&a, false))
            .await
            .expect("a permanent error is not tried again")
            .unwrap_err();
        assert!(err.contains("AccessDenied: Access Denied"), "{err}");
        assert!(a.exists(), "kept after a failed upload");
    }
}
