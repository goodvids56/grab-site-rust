//! Duplicate page detection: strip the parts of a page body that change on
//! every load (timestamps, tokens, the page's own URL, ...), so that pages
//! with the same content hash the same.
//!
//! Also the `dupespotter` developer tool, which fetches two URLs and shows
//! how their bodies differ after processing.

use std::sync::LazyLock;

use md5::{Digest, Md5};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use regex::bytes::{Regex, RegexBuilder};

/// Characters Python's urllib.parse.quote leaves alone (with safe="").
const QUOTE_PLUS_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');
/// Characters Python's urllib.parse.quote leaves alone (with the default safe="/").
const QUOTE_SET: &AsciiSet = &QUOTE_PLUS_SET.remove(b'/');

/// Python's urllib.parse.quote(s).
pub fn quote(s: &str) -> String {
    utf8_percent_encode(s, QUOTE_SET).to_string()
}

/// Python's urllib.parse.quote_plus(s).
pub fn quote_plus(s: &str) -> String {
    s.split(' ')
        .map(|part| utf8_percent_encode(part, QUOTE_PLUS_SET).to_string())
        .collect::<Vec<_>>()
        .join("+")
}

/// Python's urllib.parse.unquote(s).
pub fn unquote(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

static ESCAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u)%[a-fA-F0-9]{2}").unwrap());

/// Lowercase the hex digits of each %XX escape.
pub fn lower_escapes(url: &[u8]) -> Vec<u8> {
    if !url.contains(&b'%') {
        return url.to_vec();
    }
    ESCAPE
        .replace_all(url, |c: &regex::bytes::Captures| c[0].to_ascii_lowercase())
        .into_owned()
}

/// bytes.replace(needle, b"") from Python.
fn remove_all(body: Vec<u8>, needle: &[u8]) -> Vec<u8> {
    if needle.is_empty() || needle.len() > body.len() {
        return body;
    }
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        if body[i..].starts_with(needle) {
            i += needle.len();
        } else {
            out.push(body[i]);
            i += 1;
        }
    }
    out
}

pub fn kill_path(path: &str, body: Vec<u8>) -> Vec<u8> {
    let mut body = remove_all(body, path.as_bytes());
    body = remove_all(body, path.replace('/', "\\/").as_bytes());
    let qp = quote_plus(path);
    body = remove_all(body, qp.as_bytes());
    body = remove_all(body, &lower_escapes(qp.as_bytes()));
    let without_slashes = path.replace('/', "");
    if without_slashes.chars().count() >= 5 {
        body = remove_all(body, without_slashes.as_bytes());
    }
    // For Dokuwiki
    body = remove_all(body, path.replace('/', "_").as_bytes());
    // For Drupal "jQuery.extend(Drupal.settings" line
    let jsoned = format!("\"{}\"", path.replace('/', "\\u002F"));
    body = remove_all(body, jsoned.as_bytes());
    if path.contains('%') {
        let unquoted = unquote(path);
        if unquoted.chars().count() >= 4 {
            let qp = quote_plus(&unquoted);
            body = remove_all(body, qp.as_bytes());
            body = remove_all(body, &lower_escapes(qp.as_bytes()));
        }
    }
    body
}

/// The raw path and query of url, like Python's urllib.parse.urlsplit.
fn split_path_query(url: &str) -> (&str, &str) {
    let without_fragment = url.split('#').next().unwrap_or("");
    let mut rest = without_fragment;
    if let Some(colon) = rest.find(':') {
        let scheme = &rest[..colon];
        if !scheme.is_empty()
            && scheme.chars().next().unwrap().is_ascii_alphabetic()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        {
            rest = &rest[colon + 1..];
        }
    }
    if let Some(after) = rest.strip_prefix("//") {
        rest = match after.find(['/', '?']) {
            Some(i) => &after[i..],
            None => "",
        };
    }
    match rest.split_once('?') {
        Some((path, query)) => (path, query),
        None => (rest, ""),
    }
}

fn rx(pattern: &str) -> Regex {
    RegexBuilder::new(pattern)
        .unicode(false)
        .size_limit(1 << 30)
        .dfa_size_limit(1 << 28)
        .build()
        .unwrap_or_else(|e| panic!("bad dupespotter regexp {pattern:?}: {e}"))
}

struct Rules {
    comments: Regex,
    always: Vec<Regex>,
    drupal: Vec<Regex>,
    body_class: Regex,
}

static RULES: LazyLock<Rules> = LazyLock::new(|| {
    Rules {
    // Strip HTML comments, which sometimes include timestamps or page generation stats
    comments: rx(r"(?s)<!--.{1,4000}?-->"),
    always: [
        // Drupal generates a "theme_token":"..." inside a JSON blob
        // CloudFlare has a petok:"-1413059798-86400"
        r#"(petok|_token|applicationTime)"?:("[-_A-Za-z0-9\.]+"|[0-9\.]+)"#,
        // Handle any 10-256 characters of hex or decimal
        // Minimum of 10 to handle UNIX timestamps
        r"[A-Fa-f0-9\.]{10,256}",
        // Spotted on http://mtnldelhi.in/:
        // id="tabber_container_0_991"> id="tab_1-1_340"> <a name="tab_1-1_340">
        r#"\b(id|name|class)="[^"]{0,100}[-_]\d+""#,
        // Randomized anti-spam mailto: lines
        r#"<a href="mailto:[^"@]{1,100}@[^"]{2,100}">(&#[0-9a-fA-Fx]{2,4};){3,100}</a>"#,
        // Kill twitter and facebook share buttons, no matter what kind of URL they stuffed in there.
        r#"<div class="fb-like" data-href=".*?</div>"#,
        r#"<a href="https?://twitter.com/share[^"]{0,4096}" class="twitter-share-button.*?</a>"#,
        // Drupal puts the current URL here, and the casing doesn't always match
        r#"<(link rel="(canonical|shortlink|alternate)".{1,1000}?href=|meta property="og:url" content=)"[^"]+" />"#,
        // Spotted on eff.org drupal
        r#"<link href="[^"]+" rel="alternate" hreflang="[^"]+" />"#,
        // Spotted on http://www.museodelvideojuego.com/ and http://2045.com/
        r#"<input type="hidden"[^>]{1,16384}?>"#,
        // Spotted on http://www.communauteanimalcrossing.fr/
        r#"<param name="flashvars" value="servannee=\d{4}&amp;servmois=\d{1,2}&amp;servjour=\d{1,2}&amp;servheure=\d{1,2}&amp;servminute=\d{1,2}&amp;servseconde=\d{1,2}" />"#,
        // vbulletin
        r"\(\d+ Viewing\)",
        r"Currently Active Users</a>: \d+ \(\d+ members and \d+ guests\)",
        // v= on http://vstreamers.com/v/images/css/p/videos
        // cb= on megahits.sapo.pt
        // pos= on www.smartcast.com.mx
        r"[&\?]((v|cb)=\d+|pos=[A-Za-z0-9=]+)",
        // spotted on espn.go.com and others
        r#"(splinks-|var hash = .|":"?)-?\d+"#,
        // Kill newrelic inline script
        r"window\.NREUM\|\|\(NREUM=\{\}\);NREUM\.info=\{.{1,3000}?\}",
    ]
    .into_iter()
    .map(rx)
    .collect(),
    drupal: [
        // Kill entire Drupal settings line
        r"jQuery\.extend\(Drupal.settings, ?\{.{1,40000}?\}\);",
        // Drupal generates this class id
        r"\bview-dom-id-[0-9a-f]+\b",
        // Drupal sites have randomized sidebar content with these IDs
        r#"<div class="views-field views-field-[-a-z]+">.*"#,
        // nsslabs.com has this
        r#"<div class="breadcrumb">.{1,4000}?    </div>"#,
        // sbs.com.au has generated /css_ filenames
        r"/css_[-_A-Za-z0-9]{10,100}\.css",
        // stopbadware.org has some differing autogenerated <style>
        r#"<style type="text/css" media="all">@import url\(.{1,4096}?\);</style>"#,
    ]
    .into_iter()
    .map(rx)
    .collect(),
    // Drupal generates <body class="..."> items based on the URL
    // Generated class="" also spotted on non-Drupal www.minutouno.com
    // Duplicate class="" on stopbadware.org
    body_class: rx(r#"<(body|div)( id="[^"]+")? class="[^"]+"( class="[^"]+")?( data-src="[^"]{1,2000}")?"#),
}
});

/// Return a post-processed page body that excludes irrelevant content that
/// would prevent duplicate pages from being detected as duplicates.
pub fn process_body(body: &[u8], url: &str) -> Vec<u8> {
    let rules = &*RULES;
    let drupal = body.windows(6).any(|w| w == b"Drupal");
    let mut body = body.to_vec();

    let (raw_path, query) = split_path_query(url);
    // Needed for www.tragnarion.com
    let mut path = raw_path.trim_end_matches('/');
    if let Some(p) = path.strip_prefix('/') {
        path = p;
    }
    if path.chars().count() >= 5 {
        body = kill_path(path, body);
    }

    // Drupal websites sometimes embed the current URL excluding the first
    // and/or second path component
    let shorter_path = path.split('/').skip(2).collect::<Vec<_>>().join("/");
    if shorter_path.chars().count() >= 50 {
        body = kill_path(&shorter_path, body);
    }

    if query.chars().count() >= 3 {
        let q = format!("?{query}");
        body = remove_all(body, q.as_bytes());
        body = remove_all(body, quote(&q).as_bytes());
    }

    body = rules.comments.replacen(&body, 1000, &b""[..]).into_owned();
    for r in &rules.always {
        body = r.replace_all(&body, &b""[..]).into_owned();
    }
    if drupal {
        for r in &rules.drupal {
            body = r.replace_all(&body, &b""[..]).into_owned();
        }
    }
    body = rules.body_class.replace_all(&body, &b""[..]).into_owned();
    body
}

/// MD5 digest of the bytes.
pub fn md5_digest(data: &[u8]) -> [u8; 16] {
    Md5::digest(data).into()
}

pub fn md5_url(url: &str) -> String {
    md5_digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ---- The `dupespotter` developer tool ----

/// User-Agent sent when fetching page bodies with wget: a desktop Chrome UA
/// on Windows. Chrome freezes the minor version fields to .0.0.0, so only the
/// major version needs updating when Chrome releases a new stable version.
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36";

/// wget exit codes whose output is kept: 0 for success, and 8 for an HTTP
/// error response, which --content-on-error saves on purpose.
pub const WGET_KEEP_EXIT_CODES: [i32; 2] = [0, 8];

pub const CACHE_DIR: &str = "cache";

pub fn cache_filename(url: &str) -> std::path::PathBuf {
    std::path::Path::new(CACHE_DIR).join(md5_url(url))
}

/// The body of url, from the cache or else downloaded with wget.
pub fn get_body(url: &str) -> Result<Vec<u8>, String> {
    let fname = cache_filename(url);
    if fname.exists() {
        return std::fs::read(&fname).map_err(|e| e.to_string());
    }
    let status = std::process::Command::new("wget")
        // "--" ends the options, so a URL is never read as one.
        .args(["--content-on-error", "-U", UA, "-O"])
        .arg(&fname)
        .args(["--", url])
        .status()
        .map_err(|e| format!("cannot run wget: {e}"))?;
    let code = status.code().unwrap_or(-1);
    if !WGET_KEEP_EXIT_CODES.contains(&code) || !fname.exists() {
        // Don't cache a failed download, or the next call would reuse it forever.
        let _ = std::fs::remove_file(&fname);
        return Err(format!("wget exited with status {code} for {url}"));
    }
    let info = serde_json::json!({ "url": url }).to_string();
    let mut info_name = fname.clone().into_os_string();
    info_name.push(".info.json");
    std::fs::write(info_name, info).map_err(|e| e.to_string())?;
    std::fs::read(&fname).map_err(|e| e.to_string())
}

pub fn compare_bodies(body1: &[u8], body2: &[u8], url1: &str, url2: &str) -> String {
    let a = String::from_utf8_lossy(body1);
    let b = String::from_utf8_lossy(body2);
    let diff = similar::TextDiff::from_lines(a.as_ref(), b.as_ref());
    let mut out = String::new();
    for line in diff
        .unified_diff()
        .header(url1, url2)
        .to_string()
        .split_inclusive('\n')
    {
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

pub fn compare_unprocessed_bodies(up1: &[u8], up2: &[u8], url1: &str, url2: &str) -> String {
    let body1 = process_body(up1, url1);
    let body2 = process_body(up2, url2);
    let mut out = String::new();
    out += &format!("{} == md5({url1:?})\n", md5_url(url1));
    out += &format!("{} == md5({url2:?})\n", md5_url(url2));
    out += "After processing,\n";
    out += &format!("len(body({url1:?})) == {}\n", body1.len());
    out += &format!("len(body({url2:?})) == {}\n", body2.len());
    out += &compare_bodies(&body1, &body2, url1, url2);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_matches_python() {
        assert_eq!(quote("?a=b c/d"), "%3Fa%3Db%20c/d");
        assert_eq!(quote_plus("a b/c~d"), "a+b%2Fc~d");
        assert_eq!(unquote("a%20b%ZZ"), "a b%ZZ");
    }

    #[test]
    fn lower_escapes_only_touches_escapes() {
        assert_eq!(lower_escapes(b"ABC"), b"ABC");
        assert_eq!(lower_escapes(b"A%2FB%3a"), b"A%2fB%3a");
    }

    #[test]
    fn kill_path_variants() {
        assert_eq!(kill_path("foo/bar", b"x foo/bar y".to_vec()), b"x  y");
        assert_eq!(kill_path("foo/bar", b"x foo\\/bar y".to_vec()), b"x  y");
        assert_eq!(kill_path("foo/bar", b"x foo%2Fbar y".to_vec()), b"x  y");
        assert_eq!(kill_path("foo/bar", b"x foo%2fbar y".to_vec()), b"x  y");
    }

    #[test]
    fn plain_body_unchanged() {
        let body = b"<html><body><p>Hello world</p></body></html>";
        assert_eq!(process_body(body, "http://example.com/"), body);
    }

    #[test]
    fn html_comments_stripped() {
        let a = process_body(b"<p>x</p><!-- generated in 0.1s -->", "http://e.com/");
        let b = process_body(b"<p>x</p><!-- generated in 0.2s\n -->", "http://e.com/");
        assert_eq!(a, b"<p>x</p>");
        assert_eq!(a, b);
    }

    #[test]
    fn long_hex_tokens_stripped() {
        assert_eq!(
            process_body(b"<p>t=1413059798</p>", "http://e.com/"),
            b"<p>t=</p>"
        );
    }

    #[test]
    fn hidden_inputs_stripped() {
        let body = br#"<form><input type="hidden" name="form_build_id" value="form-abc" /></form>"#;
        assert_eq!(process_body(body, "http://e.com/"), b"<form></form>");
    }

    #[test]
    fn own_url_path_removed() {
        let a = process_body(b"<a href=\"/page/one\">x</a>", "http://e.com/page/one");
        let b = process_body(b"<a href=\"/page/two\">x</a>", "http://e.com/page/two");
        assert_eq!(a, b);
    }

    #[test]
    fn different_content_stays_different() {
        let a = process_body(b"<p>apples</p>", "http://e.com/");
        let b = process_body(b"<p>oranges</p>", "http://e.com/");
        assert_ne!(a, b);
    }

    #[test]
    fn drupal_settings_stripped() {
        let body = b"Drupal <script>jQuery.extend(Drupal.settings, {\"x\": 1});</script>";
        assert_eq!(
            process_body(body, "http://e.com/"),
            b"Drupal <script></script>"
        );
    }

    #[test]
    fn canonical_link_stripped() {
        let body = br#"<link rel="canonical" href="http://e.com/A" />"#;
        assert_eq!(process_body(body, "http://e.com/"), b"");
    }

    #[test]
    fn query_removed() {
        let body = b"<a href=\"?page=2\">";
        assert_eq!(
            process_body(body, "http://e.com/x?page=2"),
            b"<a href=\"\">"
        );
    }

    #[test]
    fn md5_known_value() {
        assert_eq!(
            md5_url("http://example.com/"),
            "a6bf1757fff057f266b697df9cf176fd"
        );
    }

    #[test]
    fn ua_is_current_windows_chrome_format() {
        let re = regex::Regex::new(r"^Mozilla/5\.0 \(Windows NT 10\.0; Win64; x64\) AppleWebKit/537\.36 \(KHTML, like Gecko\) Chrome/\d+\.0\.0\.0 Safari/537\.36$").unwrap();
        assert!(re.is_match(UA));
    }

    #[test]
    fn split_path_query_is_raw() {
        assert_eq!(
            split_path_query("http://e.com/a%20b/?x=1#f"),
            ("/a%20b/", "x=1")
        );
        assert_eq!(split_path_query("http://e.com"), ("", ""));
        assert_eq!(split_path_query("http://e.com?q"), ("", "q"));
    }
}
