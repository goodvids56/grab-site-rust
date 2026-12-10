//! URL normalization and the URL rules grab-site applies.

use std::sync::LazyLock;

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use regex::Regex;
use url::Url;

/// Characters escaped in the value of _escaped_fragment_.
const FRAGMENT_VALUE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b'<')
    .add(b'>');

pub struct UrlOptions {
    /// Remove session IDs (jsessionid, phpsessid, ...) from URLs.
    pub strip_session_id: bool,
    /// Rewrite "#!frag" URLs to "?_escaped_fragment_=frag".
    pub escaped_fragment: bool,
}

impl Default for UrlOptions {
    fn default() -> Self {
        UrlOptions {
            strip_session_id: true,
            escaped_fragment: true,
        }
    }
}

static PATH_SESSION_IDS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        // ASP.NET cookieless sessions
        r"(?i)^(.*/)(\([0-9a-z]{24}\)/)(.*)$",
        r"(?i)^(.*/)(\(S\([0-9a-z]{24}\)\)/)(.*)$",
        r"(?i)^(.*/)(\(a\([0-9a-z]{24}\)\)/)(.*)$",
        r"(?i)^(.*/)(\(X\([0-9a-z]{24}\)\)/)(.*)$",
        // Java servlets
        r"(?i)^(.*)(;jsessionid=[0-9a-z]{32})(.*)$",
    ]
    .into_iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

static QUERY_SESSION_IDS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"^(.*?)(?:jsessionid=[0-9a-zA-Z]{32})&?(.*)$",
        r"(?i)^(.*?)(?:phpsessid=[0-9a-zA-Z]{32})&?(.*)$",
        r"(?i)^(.*?)(?:\bsid=[0-9a-zA-Z]{32})&?(.*)$",
        r"(?i)^(.*?)(?:ASPSESSIONID[a-zA-Z]{8}=[a-zA-Z]{24})&?(.*)$",
        r"(?i)^(.*?)(?:cfid=[^&]+&cftoken=[^&]+)&?(.*)$",
    ]
    .into_iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

fn strip_session_ids(url: &mut Url) {
    let mut path = url.path().to_string();
    for re in PATH_SESSION_IDS.iter() {
        if let Some(c) = re.captures(&path) {
            path = format!("{}{}", &c[1], &c[3]);
        }
    }
    if path != url.path() {
        url.set_path(&path);
    }
    if let Some(query) = url.query().map(String::from) {
        let mut q = query.clone();
        for re in QUERY_SESSION_IDS.iter() {
            if let Some(c) = re.captures(&q) {
                q = format!("{}{}", &c[1], &c[2]);
            }
        }
        if q != query {
            let q = q.trim_end_matches('&');
            url.set_query(if q.is_empty() { None } else { Some(q) });
        }
    }
}

/// Parse href relative to base into a normalized absolute URL, or None if it
/// is not something we can fetch (not http/https, unparseable, data:, ...).
pub fn resolve(base: &Url, href: &str, opts: &UrlOptions) -> Option<Url> {
    let href = href.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0');
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let mut url = base.join(href).ok()?;
    normalize_in_place(&mut url, opts);
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    url.host_str()?;
    Some(url)
}

/// Normalize an absolute URL string; None if it is not an http(s) URL.
pub fn normalize(url: &str, opts: &UrlOptions) -> Option<Url> {
    let mut url = Url::parse(url.trim()).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    url.host_str()?;
    normalize_in_place(&mut url, opts);
    Some(url)
}

fn normalize_in_place(url: &mut Url, opts: &UrlOptions) {
    if let Some(frag) = url.fragment().map(String::from) {
        if opts.escaped_fragment && frag.starts_with('!') {
            let value = utf8_percent_encode(&frag[1..], FRAGMENT_VALUE).to_string();
            let query = match url.query() {
                Some(q) if !q.is_empty() => format!("{q}&_escaped_fragment_={value}"),
                _ => format!("_escaped_fragment_={value}"),
            };
            url.set_query(Some(&query));
        }
        url.set_fragment(None);
    }
    if opts.strip_session_id {
        strip_session_ids(url);
    }
}

/// The netloc (host and port as written, with any userinfo) of a URL string,
/// like Python's urllib.parse.urlparse(url).netloc.
pub fn raw_netloc(url: &str) -> &str {
    let Some((_, rest)) = url.split_once("://") else {
        return "";
    };
    rest.split(['/', '?', '#']).next().unwrap_or("")
}

/// Lowercase host of url, without brackets for IPv6.
pub fn host_of(url: &Url) -> String {
    url.host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

/// The directory part of url's path: everything up to and including the last '/'.
pub fn directory_of(url: &Url) -> String {
    let path = url.path();
    match path.rfind('/') {
        Some(i) => path[..=i].to_string(),
        None => "/".into(),
    }
}

/// Video file extensions; vob, mpeg, mpg and avi are left out because they
/// are not found on the general web.
const VIDEO_EXTS: [&str; 12] = [
    "webm", "mp4", "m4v", "mkv", "ts", "3gp", "3g2", "flv", "mov", "wmv", "ogv", "ogm",
];

/// True if the URL's path ends in a video file extension. Only the path counts:
/// the query and fragment are not part of the filename, and dots in the host or
/// in directory names don't count.
pub fn has_video_ext(url: &str) -> bool {
    let path = match Url::parse(url) {
        Ok(u) => u.path().to_string(),
        Err(_) => return false,
    };
    let last = path.rsplit('/').next().unwrap_or("");
    // Like posixpath.splitext: a leading dot is not an extension.
    let trimmed = last.trim_start_matches('.');
    match trimmed.rfind('.') {
        Some(i) => VIDEO_EXTS.contains(&trimmed[i + 1..].to_ascii_lowercase().as_str()),
        None => false,
    }
}

static TWIMG_SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(":[a-z]{1,10}$").unwrap());

/// Extra URLs to queue for url: (url, inline, link type).
pub fn extra_urls(url: &str) -> Vec<(String, bool, crate::db::LinkType)> {
    use crate::db::LinkType;
    // If we see this URL, also queue the URL for the :orig quality image
    if url.starts_with("https://pbs.twimg.com/media/") {
        let new_url = format!("{}:orig", TWIMG_SIZE.replace(url, ""));
        return vec![(new_url, true, LinkType::Media)];
    }
    // Quora shows login-required screen unless you add ?share=1
    if url.starts_with("https://www.quora.com/") && !url.contains('?') {
        return vec![(format!("{url}?share=1"), false, LinkType::Html)];
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(base: &str, href: &str) -> Option<String> {
        resolve(&Url::parse(base).unwrap(), href, &UrlOptions::default()).map(|u| u.to_string())
    }

    #[test]
    fn resolves_and_normalizes() {
        assert_eq!(
            r("http://Example.COM:80/a/b", "c#frag").as_deref(),
            Some("http://example.com/a/c")
        );
        assert_eq!(
            r("http://e.com/a/", "../x y").as_deref(),
            Some("http://e.com/x%20y")
        );
        assert_eq!(
            r("http://e.com/", "https://other.com").as_deref(),
            Some("https://other.com/")
        );
        assert_eq!(r("http://e.com/", "#top"), None);
        assert_eq!(r("http://e.com/", "mailto:a@b"), None);
        assert_eq!(r("http://e.com/", "javascript:void(0)"), None);
        assert_eq!(r("http://e.com/", "data:image/png;base64,xx"), None);
        assert_eq!(r("http://e.com/", "  "), None);
    }

    #[test]
    fn escaped_fragment() {
        assert_eq!(
            r("http://e.com/", "/#!page/1").as_deref(),
            Some("http://e.com/?_escaped_fragment_=page/1")
        );
        assert_eq!(
            r("http://e.com/", "/?a=b#!x&y").as_deref(),
            Some("http://e.com/?a=b&_escaped_fragment_=x%26y")
        );
    }

    #[test]
    fn session_ids() {
        assert_eq!(
            r(
                "http://e.com/",
                "/a;jsessionid=0123456789abcdef0123456789abcdef?x=1"
            )
            .as_deref(),
            Some("http://e.com/a?x=1")
        );
        assert_eq!(
            r(
                "http://e.com/",
                "/a?x=1&PHPSESSID=0123456789abcdef0123456789abcdef"
            )
            .as_deref(),
            Some("http://e.com/a?x=1")
        );
        assert_eq!(
            r("http://e.com/", "/a?sid=0123456789abcdef0123456789abcdef").as_deref(),
            Some("http://e.com/a")
        );
        assert_eq!(
            r("http://e.com/", "/a?sid=short").as_deref(),
            Some("http://e.com/a?sid=short")
        );
    }

    #[test]
    fn video_extensions() {
        assert!(has_video_ext("http://e.com/a.mp4"));
        assert!(has_video_ext("http://e.com/a.MP4"));
        assert!(has_video_ext("http://e.com/a.webm?x=1#y"));
        assert!(!has_video_ext("http://e.com/a.html"));
        assert!(!has_video_ext("http://e.com/x?file=a.mp4"));
        assert!(!has_video_ext("http://e.mp4.com/dir.mp4/page"));
        assert!(!has_video_ext("http://e.com"));
        assert!(!has_video_ext("http://e.com/.mp4"));
    }

    #[test]
    fn extras() {
        let e = extra_urls("https://pbs.twimg.com/media/abc.jpg:large");
        assert_eq!(e[0].0, "https://pbs.twimg.com/media/abc.jpg:orig");
        assert!(e[0].1);
        let q = extra_urls("https://www.quora.com/What-is-x");
        assert_eq!(q[0].0, "https://www.quora.com/What-is-x?share=1");
        assert!(extra_urls("https://www.quora.com/x?y").is_empty());
        assert!(extra_urls("https://example.com/").is_empty());
    }

    #[test]
    fn netlocs_and_dirs() {
        assert_eq!(raw_netloc("http://a.com:8080/x"), "a.com:8080");
        assert_eq!(raw_netloc("http://a.com"), "a.com");
        assert_eq!(raw_netloc("file:///x"), "");
        assert_eq!(
            directory_of(&Url::parse("http://a/b/c.html").unwrap()),
            "/b/"
        );
        assert_eq!(directory_of(&Url::parse("http://a/b/").unwrap()), "/b/");
        assert_eq!(directory_of(&Url::parse("http://a").unwrap()), "/");
    }
}
