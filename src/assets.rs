//! Files compiled into the binaries: the dashboard served by gs-server, the
//! page served by `grab-site --gui`, the ignore sets, and the default cookies.
//!
//! Only paths listed in [`ASSETS`] are served, so a request can never reach an
//! arbitrary file. The dashboard's JavaScript is split into ES modules under
//! assets/dashboard/; each one must be listed so the browser can load it.

pub struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub body: &'static [u8],
}

pub const HTML: &str = "text/html; charset=UTF-8";
pub const CSS: &str = "text/css; charset=UTF-8";
pub const JS: &str = "text/javascript; charset=UTF-8";

macro_rules! asset {
    ($path:literal, $file:literal, $ct:expr) => {
        Asset {
            path: $path,
            content_type: $ct,
            body: include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/", $file)),
        }
    };
}

pub static ASSETS: &[Asset] = &[
    asset!("/", "dashboard.html", HTML),
    asset!("/favicon.ico", "favicon.ico", "image/x-icon"),
    asset!("/dashboard/dashboard.css", "dashboard/dashboard.css", CSS),
    asset!("/dashboard/app.js", "dashboard/app.js", JS),
    asset!(
        "/dashboard/context-menu.js",
        "dashboard/context-menu.js",
        JS
    ),
    asset!("/dashboard/jobs.js", "dashboard/jobs.js", JS),
    asset!("/dashboard/queue.js", "dashboard/queue.js", JS),
    asset!("/dashboard/renderer.js", "dashboard/renderer.js", JS),
    asset!("/dashboard/theme.js", "dashboard/theme.js", JS),
    asset!("/dashboard/util.js", "dashboard/util.js", JS),
];

/// The page served by `grab-site --gui`.
pub static GUI_ASSETS: &[Asset] = &[
    asset!("/", "gui.html", HTML),
    asset!("/favicon.ico", "favicon.ico", "image/x-icon"),
    // The dashboard's look, shared rather than copied.
    asset!("/dashboard/dashboard.css", "dashboard/dashboard.css", CSS),
    asset!("/dashboard/theme.js", "dashboard/theme.js", JS),
    asset!("/gui/gui.css", "gui/gui.css", CSS),
    asset!("/gui/app.js", "gui/app.js", JS),
    asset!("/gui/args.js", "gui/args.js", JS),
];

/// The `--gui` asset for an exact request path, or None if it is not served.
pub fn lookup_gui(request_path: &str) -> Option<&'static Asset> {
    GUI_ASSETS.iter().find(|a| a.path == request_path)
}

pub static NOT_FOUND_PAGE: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/404.html"));

/// The asset for an exact request path, or None if it is not served.
pub fn lookup(request_path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|a| a.path == request_path)
}

/// Cookies loaded into every crawl (age gates and similar), in Netscape format.
pub static DEFAULT_COOKIES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/default_cookies.txt"
));

macro_rules! igset {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/ignore_sets/", $name)),
        )
    };
}

/// The shipped ignore sets, by name.
pub static IGNORE_SETS: &[(&str, &str)] = &[
    igset!("blogs"),
    igset!("coppermine"),
    igset!("facebook"),
    igset!("forums"),
    igset!("global"),
    igset!("imdb"),
    igset!("mediawiki"),
    igset!("meetupeverywhere"),
    igset!("nogravatar"),
    igset!("noonion"),
    igset!("nosortedindex"),
    igset!("pinterest"),
    igset!("reddit"),
    igset!("singletumblr"),
    igset!("twitter"),
    igset!("youtube"),
];

/// The contents of a shipped ignore set.
pub fn ignore_set(name: &str) -> Option<&'static str> {
    IGNORE_SETS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, body)| *body)
}

/// The names of all shipped ignore sets, sorted.
pub fn ignore_set_names() -> Vec<&'static str> {
    let mut names: Vec<_> = IGNORE_SETS.iter().map(|(n, _)| *n).collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::Regex;

    #[test]
    fn serves_listed_paths() {
        assert_eq!(lookup("/").unwrap().content_type, HTML);
        assert_eq!(lookup("/dashboard/app.js").unwrap().content_type, JS);
        assert_eq!(lookup("/favicon.ico").unwrap().content_type, "image/x-icon");
    }

    #[test]
    fn rejects_unlisted_and_traversal_paths() {
        for path in [
            "",
            "/dashboard.html",
            "/../Cargo.toml",
            "/dashboard/",
            "/dashboard/../dashboard.html",
            "/404.html",
        ] {
            assert!(lookup(path).is_none(), "{path:?}");
        }
    }

    #[test]
    fn page_references_are_all_served() {
        let html = std::str::from_utf8(lookup("/").unwrap().body).unwrap();
        let re = Regex::new(r#"(?:src|href)="(dashboard/[^"]+)""#).unwrap();
        let mut found = 0;
        for cap in re.captures_iter(html) {
            found += 1;
            assert!(
                lookup(&format!("/{}", &cap[1])).is_some(),
                "{} not served",
                &cap[1]
            );
        }
        assert!(found >= 2);
    }

    #[test]
    fn module_imports_are_all_served() {
        let re = Regex::new(r#"from "\./([^"]+)""#).unwrap();
        for asset in ASSETS.iter().filter(|a| a.content_type == JS) {
            let text = std::str::from_utf8(asset.body).unwrap();
            for cap in re.captures_iter(text) {
                assert!(
                    lookup(&format!("/dashboard/{}", &cap[1])).is_some(),
                    "{} imported by {} is not served",
                    &cap[1],
                    asset.path
                );
            }
        }
    }

    #[test]
    fn every_ignore_set_file_is_embedded() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/ignore_sets");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        on_disk.sort();
        assert_eq!(on_disk, ignore_set_names());
    }

    // Static checks on the dashboard JavaScript, which takes data from any grabber.

    fn all_js() -> String {
        ASSETS
            .iter()
            .filter(|a| a.content_type == JS)
            .map(|a| std::str::from_utf8(a.body).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn safe_href_regex() -> Regex {
        let js = all_js();
        let re = Regex::new(
            r#"const safeHref = \(url\) => \(typeof url === "string" && /(.+?)/i\.test\(url\)"#,
        )
        .unwrap();
        let pattern = &re.captures(&js).expect("safeHref not found")[1];
        Regex::new(&format!("(?i){pattern}")).unwrap()
    }

    #[test]
    fn safe_href_accepts_only_absolute_web_urls() {
        let re = safe_href_regex();
        for ok in [
            "http://example.com/",
            "https://example.com/a?b=c",
            "ftp://files.example.com/x",
            "HTTPS://EXAMPLE.COM/",
        ] {
            assert!(re.is_match(ok), "{ok}");
        }
        for bad in [
            "javascript:alert(1)",
            "  javascript:alert(1)",
            "data:text/html,<script>",
            "vbscript:msgbox",
            "file:///etc/passwd",
            "",
            "/relative",
            "example.com",
            "//example.com/x",
            "https:/x",
        ] {
            assert!(!re.is_match(bad), "{bad}");
        }
    }

    #[test]
    fn no_html_injection_sinks_and_guarded_hrefs() {
        let js = all_js();
        for sink in ["innerHTML", "outerHTML", "insertAdjacentHTML"] {
            assert!(!js.contains(sink), "{sink}");
        }
        let assign = Regex::new(r"\.href\s*=\s*([^;]+);").unwrap();
        for c in assign.captures_iter(&js) {
            assert_eq!(c[1].trim(), "safe");
        }
        let attrs = Regex::new(r#"["']?\bhref["']?\s*:\s*([^,}\)]+)"#).unwrap();
        let values: Vec<String> = attrs
            .captures_iter(&js)
            .map(|c| c[1].trim().to_string())
            .collect();
        assert!(!values.is_empty());
        for v in values {
            assert!(
                v.starts_with("safeHref(") || v == "safe",
                "unguarded href value: {v}"
            );
        }
        assert!(js.contains("if (value == null)"));
    }
}
