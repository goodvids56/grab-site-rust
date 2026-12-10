//! A cookie jar that reads and writes Netscape cookies.txt files.

use std::sync::Mutex;

use url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cookie {
    /// Lowercase, without a leading dot.
    pub domain: String,
    /// True to also send to subdomains of domain.
    pub include_subdomains: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Unix time; None for a session cookie.
    pub expires: Option<i64>,
    pub name: String,
    pub value: String,
}

impl Cookie {
    fn matches(&self, host: &str, path: &str, https: bool, now: i64) -> bool {
        if self.secure && !https {
            return false;
        }
        if let Some(exp) = self.expires {
            if exp != 0 && exp < now {
                return false;
            }
        }
        let domain_ok = host == self.domain
            || (self.include_subdomains && host.ends_with(&format!(".{}", self.domain)));
        domain_ok && path_matches(path, &self.path)
    }
}

/// RFC 6265 path-match.
fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    request_path.starts_with(cookie_path)
        && (cookie_path.ends_with('/') || request_path[cookie_path.len()..].starts_with('/'))
}

/// The default cookie path for a request path (RFC 6265 section 5.1.4).
fn default_path(request_path: &str) -> String {
    if !request_path.starts_with('/') {
        return "/".into();
    }
    match request_path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => request_path[..i].to_string(),
    }
}

#[derive(Default)]
pub struct CookieJar {
    cookies: Mutex<Vec<Cookie>>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl CookieJar {
    pub fn new() -> CookieJar {
        CookieJar::default()
    }

    fn insert(&self, cookie: Cookie) {
        let mut cookies = self.cookies.lock().unwrap();
        cookies.retain(|c| {
            !(c.domain == cookie.domain && c.path == cookie.path && c.name == cookie.name)
        });
        cookies.push(cookie);
    }

    /// Load cookies in Netscape cookies.txt format.
    pub fn load_netscape(&self, text: &str) {
        for line in text.lines() {
            let mut line = line.trim_end_matches('\r');
            let mut http_only = false;
            if let Some(rest) = line.strip_prefix("#HttpOnly_") {
                line = rest;
                http_only = true;
            } else if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() < 7 {
                continue;
            }
            let raw_domain = fields[0].trim();
            let include_subdomains =
                fields[1].eq_ignore_ascii_case("TRUE") || raw_domain.starts_with('.');
            let expires = fields[4].trim().parse::<i64>().ok().filter(|&e| e != 0);
            self.insert(Cookie {
                domain: raw_domain.trim_start_matches('.').to_ascii_lowercase(),
                include_subdomains,
                path: fields[2].to_string(),
                secure: fields[3].eq_ignore_ascii_case("TRUE"),
                http_only,
                expires,
                name: fields[5].to_string(),
                value: fields[6..].join("\t"),
            });
        }
    }

    /// The jar in Netscape cookies.txt format.
    pub fn to_netscape(&self) -> String {
        let mut out = String::from("# Netscape HTTP Cookie File\n# Written by grab-site.\n\n");
        for c in self.cookies.lock().unwrap().iter() {
            let domain = if c.include_subdomains {
                format!(".{}", c.domain)
            } else {
                c.domain.clone()
            };
            let prefix = if c.http_only { "#HttpOnly_" } else { "" };
            out.push_str(&format!(
                "{prefix}{domain}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                if c.include_subdomains {
                    "TRUE"
                } else {
                    "FALSE"
                },
                c.path,
                if c.secure { "TRUE" } else { "FALSE" },
                c.expires.unwrap_or(0),
                c.name,
                c.value
            ));
        }
        out
    }

    /// The Cookie header value to send with a request for url, if any.
    pub fn header_for(&self, url: &Url) -> Option<String> {
        let host = url.host_str()?.to_ascii_lowercase();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let https = url.scheme() == "https";
        let now = now();
        let cookies = self.cookies.lock().unwrap();
        let mut matching: Vec<&Cookie> = cookies
            .iter()
            .filter(|c| c.matches(host, url.path(), https, now))
            .collect();
        // Longer paths first (RFC 6265 section 5.4).
        matching.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        if matching.is_empty() {
            return None;
        }
        Some(
            matching
                .iter()
                .map(|c| format!("{}={}", c.name, c.value))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    /// Store a Set-Cookie header received in response to url.
    pub fn set_from_header(&self, url: &Url, header: &str) {
        let Some(host) = url.host_str() else { return };
        let host = host.to_ascii_lowercase();
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|nv| nv.split_once('=')) else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let mut cookie = Cookie {
            domain: host.clone(),
            include_subdomains: false,
            path: default_path(url.path()),
            secure: false,
            http_only: false,
            expires: None,
            name: name.to_string(),
            value: value.trim().to_string(),
        };
        let mut max_age = None;
        for attr in parts {
            let (key, val) = match attr.split_once('=') {
                Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim()),
                None => (attr.trim().to_ascii_lowercase(), ""),
            };
            match key.as_str() {
                "domain" if !val.is_empty() => {
                    let d = val.trim_start_matches('.').to_ascii_lowercase();
                    // A server may only set cookies for its own domain or a parent of it.
                    if host != d && !host.ends_with(&format!(".{d}")) {
                        return;
                    }
                    cookie.domain = d;
                    cookie.include_subdomains = true;
                }
                "path" if val.starts_with('/') => cookie.path = val.to_string(),
                "secure" => cookie.secure = true,
                "httponly" => cookie.http_only = true,
                "max-age" => max_age = val.parse::<i64>().ok(),
                "expires" => {
                    if let Some(t) = parse_cookie_date(val) {
                        cookie.expires = Some(t);
                    }
                }
                _ => {}
            }
        }
        if let Some(age) = max_age {
            cookie.expires = Some(if age <= 0 { 1 } else { now() + age });
        }
        if matches!(cookie.expires, Some(t) if t < now()) {
            // An expired cookie deletes any stored one.
            self.cookies.lock().unwrap().retain(|c| {
                !(c.domain == cookie.domain && c.path == cookie.path && c.name == cookie.name)
            });
            return;
        }
        self.insert(cookie);
    }
}

fn parse_cookie_date(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc2822(text) {
        return Some(t.timestamp());
    }
    for fmt in [
        "%a, %d-%b-%Y %H:%M:%S GMT",
        "%a, %d %b %Y %H:%M:%S GMT",
        "%A, %d-%b-%y %H:%M:%S GMT",
        "%a %b %e %H:%M:%S %Y",
    ] {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(text, fmt) {
            return Some(t.and_utc().timestamp());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_cookies_load() {
        let jar = CookieJar::new();
        jar.load_netscape(crate::assets::DEFAULT_COOKIES);
        let h = jar
            .header_for(&Url::parse("https://old.reddit.com/r/x/").unwrap())
            .unwrap();
        assert!(h.contains("over18=1"), "{h}");
        assert!(
            jar.header_for(&Url::parse("https://example.com/").unwrap())
                .is_none()
        );
        let steam = jar
            .header_for(&Url::parse("https://store.steampowered.com/app/1").unwrap())
            .unwrap();
        assert!(steam.contains("birthtime=0"));
        assert!(
            jar.header_for(&Url::parse("https://sub.store.steampowered.com/").unwrap())
                .is_none()
        );
    }

    #[test]
    fn set_cookie_round_trip() {
        let jar = CookieJar::new();
        let url = Url::parse("http://www.example.com/a/b").unwrap();
        jar.set_from_header(&url, "sid=abc; Path=/; HttpOnly");
        jar.set_from_header(&url, "local=1");
        jar.set_from_header(&url, "evil=1; Domain=other.com");
        assert_eq!(
            jar.header_for(&Url::parse("http://www.example.com/a/x").unwrap())
                .as_deref(),
            Some("local=1; sid=abc")
        );
        assert_eq!(
            jar.header_for(&Url::parse("http://www.example.com/z").unwrap())
                .as_deref(),
            Some("sid=abc")
        );
        let text = jar.to_netscape();
        let jar2 = CookieJar::new();
        jar2.load_netscape(&text);
        assert_eq!(
            jar2.header_for(&Url::parse("http://www.example.com/z").unwrap())
                .as_deref(),
            Some("sid=abc")
        );
    }

    #[test]
    fn domain_cookie_and_deletion() {
        let jar = CookieJar::new();
        let url = Url::parse("https://www.example.com/").unwrap();
        jar.set_from_header(&url, "d=1; Domain=.example.com; Secure");
        assert_eq!(
            jar.header_for(&Url::parse("https://cdn.example.com/").unwrap())
                .as_deref(),
            Some("d=1")
        );
        assert!(
            jar.header_for(&Url::parse("http://cdn.example.com/").unwrap())
                .is_none()
        );
        jar.set_from_header(&url, "d=; Domain=example.com; Max-Age=0");
        assert!(
            jar.header_for(&Url::parse("https://cdn.example.com/").unwrap())
                .is_none()
        );
    }

    #[test]
    fn paths() {
        assert!(path_matches("/a/b", "/a"));
        assert!(path_matches("/a/", "/a/"));
        assert!(!path_matches("/ab", "/a"));
        assert_eq!(default_path("/a/b"), "/a");
        assert_eq!(default_path("/a"), "/");
    }
}
