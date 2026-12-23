//! Ignore patterns: regular expressions matched against every URL before it
//! is queued or fetched.

use std::path::{Path, PathBuf};

use regex::{RegexSet, RegexSetBuilder};

use crate::assets;
use crate::util::is_http_url;

/// One compiled ignore pattern.
enum Compiled {
    /// Index into the RegexSet.
    InSet(usize),
    /// A pattern the regex crate cannot handle (lookaround, backreferences),
    /// compiled with the backtracking engine instead.
    Fancy(Box<fancy_regex::Regex>),
}

/// Matches a URL if any of several ignore patterns matches it.
///
/// Each pattern is compiled on its own, so a bad pattern is listed in
/// `rejected` and left out instead of breaking the whole set. Patterns the
/// linear-time engine accepts are matched together in one RegexSet; the rest
/// (lookaround and backreferences) fall back to a backtracking engine.
pub struct CombinedRegexp {
    /// Patterns that compiled, in input order.
    pub accepted: Vec<String>,
    /// (pattern, error message) for each pattern that did not compile.
    pub rejected: Vec<(String, String)>,
    compiled: Vec<Compiled>,
    set: RegexSet,
    has_fancy: bool,
}

const SIZE_LIMIT: usize = 256 * 1024 * 1024;

fn compile_one(pattern: &str) -> Result<(), String> {
    RegexSetBuilder::new([pattern])
        .size_limit(SIZE_LIMIT)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

impl CombinedRegexp {
    pub fn new<S: AsRef<str>>(patterns: &[S]) -> CombinedRegexp {
        let mut accepted = Vec::new();
        let mut rejected = Vec::new();
        let mut compiled = Vec::new();
        let mut set_patterns: Vec<String> = Vec::new();
        let mut has_fancy = false;
        for pattern in patterns {
            let pattern = pattern.as_ref();
            match compile_one(pattern) {
                Ok(()) => {
                    compiled.push(Compiled::InSet(set_patterns.len()));
                    set_patterns.push(pattern.to_string());
                }
                Err(plain_error) => match fancy_regex::Regex::new(pattern) {
                    Ok(rx) => {
                        compiled.push(Compiled::Fancy(Box::new(rx)));
                        has_fancy = true;
                    }
                    Err(_) => {
                        rejected.push((pattern.to_string(), plain_error));
                        continue;
                    }
                },
            }
            accepted.push(pattern.to_string());
        }
        let set = RegexSetBuilder::new(&set_patterns)
            .size_limit(SIZE_LIMIT)
            .dfa_size_limit(SIZE_LIMIT)
            .build()
            .expect("each pattern compiled alone");
        CombinedRegexp {
            accepted,
            rejected,
            compiled,
            set,
            has_fancy,
        }
    }

    /// An empty set, which ignores nothing.
    pub fn empty() -> CombinedRegexp {
        CombinedRegexp::new::<&str>(&[])
    }

    /// True if any pattern matches url.
    pub fn is_match(&self, url: &str) -> bool {
        if self.set.is_match(url) {
            return true;
        }
        self.has_fancy
            && self.compiled.iter().any(|c| match c {
                Compiled::Fancy(rx) => rx.is_match(url).unwrap_or(false),
                Compiled::InSet(_) => false,
            })
    }

    /// The first accepted pattern (in input order) that matches url.
    pub fn first_match(&self, url: &str) -> Option<&str> {
        let set_matches = self.set.matches(url);
        for (pattern, c) in self.accepted.iter().zip(&self.compiled) {
            let hit = match c {
                Compiled::InSet(i) => set_matches.matched(*i),
                Compiled::Fancy(rx) => rx.is_match(url).unwrap_or(false),
            };
            if hit {
                return Some(pattern);
            }
        }
        None
    }
}

/// True for a pattern line: not blank, and not a comment even when indented.
pub fn include_ignore_line(line: &str) -> bool {
    let stripped = line.trim();
    !stripped.is_empty() && !stripped.starts_with('#')
}

/// Fail unless entry, from --igsets, is a shipped ignore set or a URL.
pub fn check_igset(entry: &str) -> Result<(), String> {
    if is_http_url(entry) {
        return Ok(());
    }
    patterns_for_ignore_set(entry).map(|_| ())
}

/// Where a crawl directory keeps its copy of the ignore set at url.
pub fn saved_igset(dir: &Path, url: &str) -> PathBuf {
    use md5::Digest;
    // The end of the URL for people, and a hash to tell URLs apart.
    let name: String = url
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || "-_.".contains(c) => c,
            _ => '-',
        })
        .collect();
    let hash = data_encoding::HEXLOWER.encode(&md5::Md5::digest(url)[..4]);
    let tail = &name[name.len().saturating_sub(60)..];
    dir.join("igsets_from_urls").join(format!("{hash}-{tail}"))
}

/// Download the ignore set at url: a text file with one pattern per line.
pub async fn fetch_igset(url: &str) -> Result<String, String> {
    log::info!("Downloading ignore set from {url}");
    let text = igset_text(crate::http::download(url).await?)
        .map_err(|e| format!("Cannot use {url} as an ignore set: {e}"))?;
    let count = pattern_lines(&text)
        .filter(|l| include_ignore_line(l))
        .count();
    log::info!("Downloaded an ignore set of {count} patterns from {url}");
    Ok(text)
}

fn igset_text(body: Vec<u8>) -> Result<String, String> {
    let text = String::from_utf8(body).map_err(|_| "it is not UTF-8 text")?;
    // Windows editors can put a byte order mark first.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // A page's lines would be patterns too, and could match any URL.
    let start: String = text.trim_start().chars().take(14).collect();
    let start = start.to_ascii_lowercase();
    if start.starts_with("<!doctype html") || start.starts_with("<html") {
        return Err("it is a web page, not a text file; use the link to the raw file".into());
    }
    Ok(text.to_string())
}

/// Keep a downloaded ignore set in a crawl directory.
pub fn save_igset(dir: &Path, url: &str, text: &str) -> std::io::Result<()> {
    let path = saved_igset(dir, url);
    let parent = path.parent().expect("saved_igset adds a directory");
    std::fs::create_dir_all(parent)?;
    // The crawl may read it at any time, so it appears all at once.
    let part = path.with_extension("part");
    std::fs::write(&part, text)?;
    std::fs::rename(part, path)
}

/// The lines of a shipped ignore set.
pub fn patterns_for_ignore_set(name: &str) -> Result<Vec<String>, String> {
    crate::util::check_igset_name(name)?;
    let body = assets::ignore_set(name).ok_or_else(|| {
        format!(
            "no ignore set named {name:?}; available: {}",
            assets::ignore_set_names().join(", ")
        )
    })?;
    Ok(pattern_lines(body).map(String::from).collect())
}

/// Check one pattern for DIR/ignores, from --ignore.
pub fn check_pattern(pattern: &str) -> Result<String, String> {
    if pattern.contains(['\n', '\r']) {
        return Err("give each pattern its own --ignore".into());
    }
    if !include_ignore_line(pattern) {
        return Err("it is blank or a comment; write a leading # as \\#".into());
    }
    let host = "example.com".to_string();
    match CombinedRegexp::new(&expand_pattern(pattern, [&host]))
        .rejected
        .pop()
    {
        Some((_, error)) => Err(error),
        None => Ok(pattern.to_string()),
    }
}

/// The lines of an ignore file. A line ends at "\n" or "\r\n", so files
/// saved with Windows line endings work; other whitespace is kept, because
/// it can be part of a pattern.
pub fn pattern_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))
}

/// Expand {any_start_netloc} in pattern into one pattern per start host.
pub fn expand_pattern<'a, I>(pattern: &str, start_netlocs: I) -> Vec<String>
where
    I: IntoIterator<Item = &'a String>,
{
    if !pattern.contains("{any_start_netloc}") {
        return vec![pattern.to_string()];
    }
    start_netlocs
        .into_iter()
        .map(|netloc| pattern.replace("{any_start_netloc}", &regex::escape(netloc)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_and_blank_excluded() {
        assert!(!include_ignore_line(""));
        assert!(!include_ignore_line("   "));
        assert!(!include_ignore_line("# comment"));
        assert!(!include_ignore_line("   # indented comment"));
        assert!(include_ignore_line("  /pattern"));
    }

    #[test]
    fn no_patterns_ignores_nothing() {
        let c = CombinedRegexp::empty();
        assert!(!c.is_match("http://example.com/"));
        assert_eq!(c.first_match("http://example.com/"), None);
    }

    #[test]
    fn matches_any_pattern() {
        let c = CombinedRegexp::new(&["foo", "bar"]);
        assert!(c.is_match("http://x/foo"));
        assert!(c.is_match("http://x/bar"));
        assert!(!c.is_match("http://x/baz"));
    }

    #[test]
    fn alternation_inside_pattern_is_grouped() {
        let c = CombinedRegexp::new(&["^a|b$", "zzz"]);
        assert!(!c.is_match("xaxx"));
        assert!(c.is_match("axx"));
        assert!(c.is_match("xxb"));
    }

    #[test]
    fn bad_pattern_rejected_others_still_match() {
        let c = CombinedRegexp::new(&["good", "(unclosed"]);
        assert_eq!(c.accepted, vec!["good"]);
        assert_eq!(c.rejected.len(), 1);
        assert_eq!(c.rejected[0].0, "(unclosed");
        assert!(!c.rejected[0].1.is_empty());
        assert!(c.is_match("very good"));
    }

    #[test]
    fn lookaround_falls_back() {
        let c = CombinedRegexp::new(&["foo(?!bar)"]);
        assert!(c.rejected.is_empty());
        assert!(c.is_match("foobaz"));
        assert!(!c.is_match("foobar"));
    }

    #[test]
    fn leading_inline_flag_pattern_matches() {
        let c = CombinedRegexp::new(&["(?i)FOO", "bar"]);
        assert!(c.is_match("xfoox"));
        assert!(!c.is_match("BAR"));
    }

    #[test]
    fn backrefs_bind_to_their_own_group() {
        let c = CombinedRegexp::new(&["(a)\\1", "(b)\\1"]);
        assert!(c.is_match("xaax"));
        assert!(c.is_match("xbbx"));
        assert!(!c.is_match("xabx"));
    }

    #[test]
    fn first_match_is_in_input_order() {
        let c = CombinedRegexp::new(&["b(?=c)", "a", "b"]);
        assert_eq!(c.first_match("abc"), Some("b(?=c)"));
        assert_eq!(c.first_match("ab"), Some("a"));
        assert_eq!(c.first_match("b"), Some("b"));
    }

    #[test]
    fn every_shipped_set_compiles() {
        for name in assets::ignore_set_names() {
            let lines = patterns_for_ignore_set(name).unwrap();
            let patterns: Vec<String> = lines
                .iter()
                .filter(|l| include_ignore_line(l))
                .flat_map(|p| expand_pattern(p, &["example.com".to_string()]))
                .collect();
            let c = CombinedRegexp::new(&patterns);
            assert!(c.rejected.is_empty(), "{name}: {:?}", c.rejected);
        }
    }

    #[test]
    fn global_set_ignores_known_junk() {
        let lines = patterns_for_ignore_set("global").unwrap();
        let patterns: Vec<String> = lines
            .iter()
            .filter(|l| include_ignore_line(l))
            .flat_map(|p| expand_pattern(p, &["example.com".to_string()]))
            .collect();
        let c = CombinedRegexp::new(&patterns);
        assert!(c.is_match("http://example.com/js/js/js/x.js"));
        assert!(c.is_match("https://example.com/a?b=1&amp;amp;amp;c"));
        assert!(!c.is_match("https://example.com/about/"));
    }

    #[test]
    fn pattern_lines_accept_windows_line_endings() {
        let lines: Vec<&str> = pattern_lines("a\r\nb \n\r\nc").collect();
        assert_eq!(lines, vec!["a", "b ", "", "c"]);
    }

    #[test]
    fn patterns_are_checked() {
        for good in [
            "/a/",
            "x(?!y)",
            "^http://{any_start_netloc}/b",
            " c",
            r"\#d",
        ] {
            assert_eq!(check_pattern(good).unwrap(), good);
        }
        for bad in ["", "  ", "# a", "a\nb", "(", "*"] {
            assert!(check_pattern(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn igsets_from_urls() {
        let dir = Path::new("d");
        let a = saved_igset(dir, "https://e.com/x/ignores.txt?a=1");
        assert!(a.starts_with("d/igsets_from_urls"));
        let name = a.file_name().unwrap().to_str().unwrap();
        assert!(name.ends_with("-https---e.com-x-ignores.txt-a-1"), "{name}");
        assert_ne!(a, saved_igset(dir, "https://e.com/x/ignores.txt?a+1"));
        let long = saved_igset(dir, &format!("https://e.com/{}\u{e9}.txt", "x".repeat(500)));
        assert!(long.file_name().unwrap().len() < 80);

        assert!(check_igset("https://e.com/ignores.txt").is_ok());
        assert!(check_igset("global").is_ok());
        assert!(check_igset("ftp://e.com/ignores.txt").is_err());

        let text = |s: &str| igset_text(s.as_bytes().to_vec());
        assert_eq!(text("\u{feff}/a/\r\n").unwrap(), "/a/\r\n");
        assert!(text("\n<!DOCTYPE html><p>").is_err());
        assert!(text("<HTML>").is_err());
        assert!(igset_text(vec![0xff, 0xfe, b'a', 0]).is_err());

        let tmp = tempfile::tempdir().unwrap();
        save_igset(tmp.path(), "https://e.com/i", "/a/\n").unwrap();
        save_igset(tmp.path(), "https://e.com/i", "/b/\n").unwrap();
        let saved = saved_igset(tmp.path(), "https://e.com/i");
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "/b/\n");
        let files = std::fs::read_dir(saved.parent().unwrap()).unwrap();
        assert_eq!(files.count(), 1);
    }

    #[test]
    fn bad_igset_names() {
        assert!(patterns_for_ignore_set("").is_err());
        assert!(patterns_for_ignore_set("../global").is_err());
        assert!(patterns_for_ignore_set("nonexistent").is_err());
    }

    #[test]
    fn netloc_placeholder_expanded_and_escaped() {
        let netlocs = vec!["a.example.com".to_string(), "b.example:8080".to_string()];
        let mut out = expand_pattern("^https?://{any_start_netloc}/x", &netlocs);
        out.sort();
        assert_eq!(
            out,
            vec![
                "^https?://a\\.example\\.com/x",
                "^https?://b\\.example:8080/x"
            ]
        );
        assert_eq!(expand_pattern("plain", &netlocs), vec!["plain"]);
        assert!(expand_pattern("{any_start_netloc}", &Vec::<String>::new()).is_empty());
    }
}
