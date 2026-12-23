//! Command-line options for grab-site.

use clap::parser::ValueSource;
use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser};

use crate::util::{Limit, parse_delay, parse_non_negative_or_inf};

fn delay_arg(s: &str) -> Result<String, String> {
    parse_delay(s).map(|_| s.to_string())
}

fn limit_arg(s: &str) -> Result<Limit, String> {
    parse_non_negative_or_inf(s)
}

pub const DEFAULT_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:103.0) Gecko/20100101 Firefox/103.0";

/// Runs a crawl on one or more URLs.  For additional help, see
/// https://github.com/goodvids56/grab-site-rust/blob/master/README.md#usage
#[derive(Parser, Debug, Clone)]
#[command(name = "grab-site", version, about, long_about = None)]
pub struct Args {
    /// Use this many connections to fetch in parallel (default: 2).
    #[arg(long, value_name = "NUM", default_value_t = 2, value_parser = clap::value_parser!(u64).range(1..))]
    pub concurrency: u64,

    /// Alias for --concurrency.
    #[arg(long, value_name = "NUM", value_parser = clap::value_parser!(u64).range(1..))]
    pub concurrent: Option<u64>,

    /// Time to wait between requests, in milliseconds (default: 0).  Can be
    /// "NUM", or "MIN-MAX" to use a random delay between MIN and MAX for each
    /// request.  Delay applies to each concurrent fetcher, not globally.
    #[arg(long, value_name = "DELAY", default_value = "0", value_parser = delay_arg)]
    pub delay: String,

    /// Crawl under the last /path/ component recursively (the default).
    #[arg(long, overrides_with = "one")]
    pub recursive: bool,

    /// Get just START_URL (and its page requisites), without recursing.
    #[arg(long = "1", overrides_with = "recursive")]
    pub one: bool,

    /// Grab all links to a depth of 1 on other domains (the default).
    #[arg(long, overrides_with = "no_offsite_links")]
    pub offsite_links: bool,

    /// Don't follow links to other domains.
    #[arg(long, overrides_with = "offsite_links")]
    pub no_offsite_links: bool,

    /// Comma-separated list of ignore sets to use in addition to "global".
    /// Each is the name of an included set or the http(s):// URL of a text
    /// file with one regular expression per line.
    #[arg(long, value_name = "LIST", default_value = "")]
    pub igsets: String,

    /// Alias for --igsets.
    #[arg(long, value_name = "LIST", default_value = "")]
    pub ignore_sets: String,

    /// Do not add the "global" ignore set.
    #[arg(long)]
    pub no_global_igset: bool,

    /// Copy this file to DIR/ignores before the crawl begins.
    #[arg(long, value_name = "FILE")]
    pub import_ignores: Option<String>,

    /// Add this regular expression to DIR/ignores before the crawl begins,
    /// after those of --import-ignores.  Can be given more than once.
    #[arg(long, value_name = "REGEX", allow_hyphen_values = true,
          value_parser = crate::ignores::check_pattern)]
    pub ignore: Vec<String>,

    /// Print all URLs being ignored to the terminal and dashboard.
    #[arg(long, overrides_with = "igoff")]
    pub igon: bool,

    /// Don't print ignored URLs (the default).
    #[arg(long, overrides_with = "igon")]
    pub igoff: bool,

    /// Print a lot of debugging information.
    #[arg(long)]
    pub debug: bool,

    /// Download videos (the default).
    #[arg(long, overrides_with = "no_video")]
    pub video: bool,

    /// Skip the download of videos by both mime type and file extension.
    /// Skipped videos are logged to DIR/skipped_videos.
    #[arg(long, overrides_with = "video")]
    pub no_video: bool,

    /// Load list of URLs-to-grab from a local file or from a URL; like wget -i.
    /// File must be a newline-delimited list of URLs.  Combine with --1 to
    /// avoid a recursive crawl on each URL.
    #[arg(short = 'i', long, value_name = "FILE_OR_URL")]
    pub input_file: Option<String>,

    /// Skip the download of any response that claims a Content-Length larger
    /// than N (default: -1, don't skip anything).
    #[arg(long, value_name = "N", default_value_t = -1, allow_negative_numbers = true,
          value_parser = clap::value_parser!(i64).range(-1..))]
    pub max_content_length: i64,

    /// Recurse this many levels (default: inf).
    #[arg(long, value_name = "NUM", default_value = "inf", value_parser = limit_arg)]
    pub level: Limit,

    /// Recurse this many levels for page requisites (default: 5).
    #[arg(long, value_name = "NUM", default_value = "5", value_parser = limit_arg)]
    pub page_requisites_level: Limit,

    /// Try to limit each WARC file to around BYTES bytes before rolling over to
    /// a new WARC file (default: 5368709120, which is 5GiB).
    #[arg(long, value_name = "BYTES", default_value_t = 5368709120, value_parser = clap::value_parser!(u64).range(1..))]
    pub warc_max_size: u64,

    /// Send User-Agent: STRING instead of pretending to be Firefox on Windows.
    #[arg(long, value_name = "STRING", default_value = DEFAULT_UA)]
    pub ua: String,

    /// Additional crawler options, in the syntax of wpull (whose options
    /// grab-site 3 passed through).  Split like a shell command line.
    /// Supported: --load-cookies=FILE, --header=HEADER, --tries=N,
    /// --max-redirect=N, --timeout=SECS, --dns-timeout=SECS,
    /// --connect-timeout=SECS, --read-timeout=SECS, --no-warc-compression,
    /// --warc-header=HEADER, --no-strip-session-id, --no-escaped-fragment,
    /// --inet6, and the no-ops --no-skip-getaddrinfo, --no-check-certificate
    /// and --no-robots.
    #[arg(
        long,
        value_name = "ARGS",
        default_value = "",
        allow_hyphen_values = true
    )]
    pub wpull_args: String,

    /// Queue URLs from sitemap.xml and robots.txt at the root of the site (the default).
    #[arg(long, overrides_with = "no_sitemaps")]
    pub sitemaps: bool,

    /// Don't queue URLs from sitemaps.
    #[arg(long, overrides_with = "sitemaps")]
    pub no_sitemaps: bool,

    /// Skip the extraction of links from pages that look like duplicates of
    /// earlier pages (the default).
    #[arg(long, overrides_with = "no_dupespotter")]
    pub dupespotter: bool,

    /// Disable the duplicate page detector; use this for sites that are directory listings.
    #[arg(long, overrides_with = "dupespotter")]
    pub no_dupespotter: bool,

    /// Use id ID for the crawl instead of a random 128-bit id. This must be
    /// unique for every crawl.
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,

    /// Put control files, temporary files, and unfinished WARCs in DIR, which
    /// must not exist yet or must be empty; use --resume to continue a crawl in
    /// it (default: a directory name based on the URL, date, and first 8
    /// characters of the id).
    #[arg(long, value_name = "DIR")]
    pub dir: Option<String>,

    /// Resume an interrupted crawl in the existing directory given by --dir.
    /// The URL queue, control files, and WARC progress are reused; START_URL
    /// and --input-file are taken from the directory.  Options given again on
    /// the command line replace the stored values for --concurrency, --delay,
    /// --max-content-length, --igsets, --no-global-igset, --video, --igon,
    /// --import-ignores and --ignore.  Other options (e.g. --level, --ua) are not
    /// remembered and must be repeated.
    #[arg(long)]
    pub resume: bool,

    /// Absolute path to a directory into which finished .warc.gz and .cdx files
    /// will be moved.
    #[arg(long, value_name = "FINISHED_WARC_DIR")]
    pub finished_warc_dir: Option<String>,

    /// A comma-separated list of HTTP status codes to treat as a permanent
    /// error and therefore *not* retry.
    #[arg(
        long,
        value_name = "STATUS_CODES",
        default_value = "401,403,404,405,410"
    )]
    pub permanent_error_status_codes: String,

    /// Open a page in your web browser for starting crawls, watching their
    /// output, changing their ignores, delay and concurrency, and stopping
    /// and resuming them, instead of crawling from the command line.  The
    /// page is served on 127.0.0.1 only, at an address with a secret token
    /// that grab-site prints.  Crawls run in the current directory.  Press
    /// ctrl-c to quit; running crawls are stopped gracefully first.
    #[arg(long, help_heading = "GUI", conflicts_with_all = ["start_url", "input_file", "resume"])]
    pub gui: bool,

    /// The port --gui listens on (default: 0, any free port).
    #[arg(long, value_name = "PORT", default_value_t = 0, help_heading = "GUI")]
    pub gui_port: u16,

    /// With --gui, print the page's address instead of opening a browser.
    #[arg(long, help_heading = "GUI")]
    pub no_browser: bool,

    /// Upload the finished WARC files, the meta WARC holding the crawl log,
    /// and the CDX index to an item on archive.org, like ArchiveBot does.
    /// Each WARC is uploaded as soon as it is finished, while the crawl goes
    /// on.  The archive.org keys come from IA_ACCESS_KEY and IA_SECRET_KEY,
    /// from a login with IA_EMAIL and IA_PASSWORD, or from the file saved by
    /// `gs-ia-upload login`; see the README.
    #[arg(long, help_heading = "archive.org upload")]
    pub upload_to_ia: bool,

    /// Instead of crawling, upload the crawl in --dir to archive.org: those
    /// of its WARCs, meta WARC and CDX (as --ia-files chooses) that were not
    /// uploaded yet.  Use this for a crawl that ran without --upload-to-ia, or
    /// whose uploads failed; the crawl must be over.  The item is --ia-item,
    /// or else the one the crawl uploaded into, or else the default.  Give
    /// --finished-warc-dir too if the crawl moved its WARCs there.
    #[arg(long, help_heading = "archive.org upload", requires = "dir",
          conflicts_with_all = ["start_url", "input_file", "resume", "gui"])]
    pub upload_only: bool,

    /// Wait until the crawl is over before uploading anything, instead of
    /// uploading each WARC as soon as it is finished.
    #[arg(long, help_heading = "archive.org upload")]
    pub ia_upload_at_end: bool,

    /// Comma-separated list of the files to upload: "warc" (the crawl's
    /// WARCs), "meta" (the meta WARC holding the crawl log) and "cdx" (the
    /// index).
    #[arg(long, value_name = "LIST", default_value = "warc,meta,cdx",
          value_parser = ia_files_arg, help_heading = "archive.org upload")]
    pub ia_files: IaFiles,

    #[command(flatten, next_help_heading = "archive.org upload")]
    pub ia: IaArgs,

    /// URLs to crawl.
    #[arg(value_name = "START_URL")]
    pub start_url: Vec<String>,
}

/// Which of a crawl's files --upload-to-ia uploads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IaFiles {
    pub warc: bool,
    pub meta: bool,
    pub cdx: bool,
}

fn ia_files_arg(s: &str) -> Result<IaFiles, String> {
    let mut files = IaFiles {
        warc: false,
        meta: false,
        cdx: false,
    };
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part {
            "warc" => files.warc = true,
            "meta" => files.meta = true,
            "cdx" => files.cdx = true,
            other => {
                return Err(format!(
                    "unknown file kind {other:?}; use warc, meta and cdx"
                ));
            }
        }
    }
    if !(files.warc || files.meta || files.cdx) {
        return Err("name at least one of warc, meta and cdx".into());
    }
    Ok(files)
}

fn ia_meta_arg(s: &str) -> Result<(String, String), String> {
    crate::ia::parse_meta(s)
}

fn ia_tries_arg(s: &str) -> Result<u32, String> {
    s.parse::<u32>()
        .ok()
        .filter(|n| (1..=1000).contains(n))
        .ok_or_else(|| format!("{s:?} is not a number from 1 to 1000"))
}

/// Options for uploading to archive.org, shared by grab-site (as --ia-*)
/// and gs-ia-upload.  ITEM, TITLE, DESCRIPTION, SUBJECT and the values of
/// --ia-meta may hold the placeholders {url} (the start URL), {domain} (its
/// host name), {date} (the date the crawl started, YYYY-MM-DD, UTC), {time}
/// (the time it started, HH:MM:SS, UTC), {datetime} (both together,
/// YYYYMMDDHHMMSS), {id} (the crawl id), {id8} (its first 8 characters) and
/// {warc_name} (the WARC files' base name).
#[derive(clap::Args, Debug, Clone, Default, PartialEq)]
pub struct IaArgs {
    /// The archive.org item to upload into, created if it does not exist;
    /// may hold placeholders (default for grab-site:
    /// "webcrawl-{domain}-{datetime}").  Characters that identifiers can't
    /// hold become '-'.  A resumed crawl keeps the item it started with.
    #[arg(long = "ia-item", value_name = "ITEM")]
    pub item: Option<String>,

    /// Put a new item in this collection instead of opensource_media;
    /// repeat for several.  Only some collections are added to the Wayback
    /// Machine.
    #[arg(long = "ia-collection", value_name = "NAME")]
    pub collection: Vec<String>,

    /// The item's title (default: "Web Crawl {domain} {date} {time}").
    #[arg(long = "ia-title", value_name = "TITLE")]
    pub title: Option<String>,

    /// The item's description (default: "Web crawl of {url} on {date}
    /// {time}").
    #[arg(long = "ia-description", value_name = "TEXT")]
    pub description: Option<String>,

    /// A subject (keyword) of the item; repeat for several.  Replaces the
    /// default subjects, "Web Crawl" and "{domain}".
    #[arg(long = "ia-subject", value_name = "SUBJECT")]
    pub subject: Vec<String>,

    /// The item's media type (default: web).
    #[arg(long = "ia-mediatype", value_name = "TYPE")]
    pub mediatype: Option<String>,

    /// Set any other metadata field of a new item, as KEY:VALUE; repeat for
    /// several, or for several values of one key.  Replaces the default
    /// value of the same key (such as scanner, which is grab-site's page and version).
    #[arg(long = "ia-meta", value_name = "KEY:VALUE", value_parser = ia_meta_arg)]
    pub meta: Vec<(String, String)>,

    /// Do not ask archive.org to derive the item (index the WARCs) after the
    /// last upload, which it otherwise does.
    #[arg(long = "no-ia-derive", overrides_with = "derive")]
    pub no_derive: bool,

    /// Deriving is the default; --ia-derive is still accepted so that older
    /// command lines work, and undoes an earlier --no-ia-derive.
    #[arg(long = "ia-derive", hide = true, overrides_with = "no_derive")]
    pub derive: bool,

    /// Delete each local file once it has been uploaded.
    #[arg(long = "ia-delete-after-upload")]
    pub delete_after_upload: bool,

    /// Try each upload this many times before giving up (default: 10).
    /// The wait between tries starts at 30 seconds and doubles each time, up
    /// to 10 minutes.
    #[arg(long = "ia-tries", value_name = "NUM", value_parser = ia_tries_arg)]
    pub tries: Option<u32>,

    /// Read the archive.org keys from this ia.ini-style file instead of the
    /// environment or the default config file.
    #[arg(long = "ia-config", value_name = "FILE")]
    pub config: Option<String>,
}

impl IaArgs {
    /// Whether any of these options was given.
    pub fn any_given(&self) -> bool {
        *self != IaArgs::default()
    }
}

impl Args {
    pub fn recursive(&self) -> bool {
        !self.one
    }
    pub fn offsite_links(&self) -> bool {
        !self.no_offsite_links
    }
    pub fn igon(&self) -> bool {
        self.igon
    }
    pub fn video(&self) -> bool {
        !self.no_video
    }
    pub fn sitemaps(&self) -> bool {
        !self.no_sitemaps
    }
    pub fn dupespotter(&self) -> bool {
        !self.no_dupespotter
    }
    /// --concurrent overrides --concurrency.
    pub fn effective_concurrency(&self) -> u64 {
        self.concurrent.unwrap_or(self.concurrency)
    }
    /// --ignore-sets overrides --igsets.
    pub fn effective_igsets(&self) -> &str {
        if self.ignore_sets.is_empty() {
            &self.igsets
        } else {
            &self.ignore_sets
        }
    }
}

/// Options whose values are stored in control files. A resumed crawl keeps
/// the stored values, unless the option is given again on the command line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Explicit {
    pub concurrency: bool,
    pub delay: bool,
    pub max_content_length: bool,
    pub igsets: bool,
    pub video: bool,
    pub igon: bool,
    pub import_ignores: bool,
}

fn given(m: &ArgMatches, ids: &[&str]) -> bool {
    ids.iter()
        .any(|id| m.value_source(id) == Some(ValueSource::CommandLine))
}

impl Explicit {
    pub fn from_matches(m: &ArgMatches) -> Explicit {
        Explicit {
            concurrency: given(m, &["concurrency", "concurrent"]),
            delay: given(m, &["delay"]),
            max_content_length: given(m, &["max_content_length"]),
            igsets: given(m, &["igsets", "ignore_sets", "no_global_igset"]),
            video: given(m, &["video", "no_video"]),
            igon: given(m, &["igon", "igoff"]),
            import_ignores: given(m, &["import_ignores", "ignore"]),
        }
    }
}

/// Parse a command line (including the program name).
pub fn parse_from<I, T>(argv: I) -> Result<(Args, Explicit), clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let mut cmd = Args::command();
    let matches = cmd.try_get_matches_from_mut(argv)?;
    let args = Args::from_arg_matches(&matches)?;
    // clap's `requires` counts --gui's default value as given, so check here.
    if !args.gui && given(&matches, &["gui_port", "no_browser"]) {
        return Err(cmd.error(
            clap::error::ErrorKind::MissingRequiredArgument,
            "--gui-port and --no-browser can only be used with --gui",
        ));
    }
    Ok((args, Explicit::from_matches(&matches)))
}

/// Settings taken from --wpull-args.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineArgs {
    pub load_cookies: Vec<String>,
    pub headers: Vec<(String, String)>,
    pub tries: u64,
    pub max_redirect: u32,
    pub dns_timeout: f64,
    pub connect_timeout: f64,
    pub read_timeout: f64,
    pub warc_compression: bool,
    pub warc_headers: Vec<(String, String)>,
    pub strip_session_id: bool,
    pub escaped_fragment: bool,
    pub inet4_only: bool,
}

impl Default for EngineArgs {
    fn default() -> Self {
        EngineArgs {
            load_cookies: Vec::new(),
            headers: Vec::new(),
            tries: 3,
            max_redirect: 8,
            dns_timeout: 20.0,
            connect_timeout: 20.0,
            read_timeout: 900.0,
            warc_compression: true,
            warc_headers: Vec::new(),
            strip_session_id: true,
            escaped_fragment: true,
            inet4_only: true,
        }
    }
}

fn header_pair(s: &str, what: &str) -> Result<(String, String), String> {
    let (k, v) = s
        .split_once(':')
        .ok_or_else(|| format!("{what} {s:?} must look like \"Name: value\""))?;
    let (k, v) = (k.trim(), v.trim());
    if k.is_empty() || k.contains(['\r', '\n']) || v.contains(['\r', '\n']) {
        return Err(format!("{what} {s:?} is not a valid header"));
    }
    Ok((k.to_string(), v.to_string()))
}

/// Parse the --wpull-args string.
pub fn parse_engine_args(text: &str) -> Result<EngineArgs, String> {
    let words = shell_words::split(text).map_err(|e| format!("--wpull-args: {e}"))?;
    let mut out = EngineArgs::default();
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        let (name, inline_value) = match word.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (word.clone(), None),
        };
        let takes_value = matches!(
            name.as_str(),
            "--load-cookies"
                | "--header"
                | "--tries"
                | "-t"
                | "--max-redirect"
                | "--timeout"
                | "-T"
                | "--dns-timeout"
                | "--connect-timeout"
                | "--read-timeout"
                | "--warc-header"
        );
        let value = if takes_value {
            match inline_value {
                Some(v) => v,
                None => {
                    i += 1;
                    words
                        .get(i)
                        .cloned()
                        .ok_or_else(|| format!("--wpull-args: {name} needs a value"))?
                }
            }
        } else {
            if inline_value.is_some() {
                return Err(format!("--wpull-args: {name} takes no value"));
            }
            String::new()
        };
        let num = |v: &str| -> Result<f64, String> {
            v.parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| format!("--wpull-args: {name} needs a positive number, not {v:?}"))
        };
        let int = |v: &str| -> Result<u64, String> {
            v.parse::<u64>()
                .map_err(|_| format!("--wpull-args: {name} needs a whole number, not {v:?}"))
        };
        match name.as_str() {
            "--load-cookies" => out.load_cookies.push(value),
            "--header" => out.headers.push(header_pair(&value, "--header")?),
            "--warc-header" => out.warc_headers.push(header_pair(&value, "--warc-header")?),
            "--tries" | "-t" => out.tries = int(&value)?.max(1),
            "--max-redirect" => out.max_redirect = int(&value)?.min(u32::MAX as u64) as u32,
            "--timeout" | "-T" => {
                let n = num(&value)?;
                out.dns_timeout = n;
                out.connect_timeout = n;
                out.read_timeout = n;
            }
            "--dns-timeout" => out.dns_timeout = num(&value)?,
            "--connect-timeout" => out.connect_timeout = num(&value)?,
            "--read-timeout" => out.read_timeout = num(&value)?,
            "--no-warc-compression" => out.warc_compression = false,
            "--no-strip-session-id" => out.strip_session_id = false,
            "--no-escaped-fragment" => out.escaped_fragment = false,
            "--inet6" | "--no-inet4-only" => out.inet4_only = false,
            // Behaviors that are always on, accepted so old command lines keep working.
            "--no-skip-getaddrinfo"
            | "--no-check-certificate"
            | "--no-robots"
            | "--strip-session-id"
            | "--escaped-fragment"
            | "--inet4-only" => {}
            other => return Err(format!("--wpull-args: unsupported option {other:?}")),
        }
        i += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<(Args, Explicit), clap::Error> {
        parse_from(std::iter::once("grab-site").chain(args.iter().copied()))
    }

    #[test]
    fn defaults() {
        let (a, e) = parse(&["http://e.com/"]).unwrap();
        assert!(
            a.recursive()
                && a.offsite_links()
                && a.video()
                && a.sitemaps()
                && a.dupespotter()
                && !a.igon()
        );
        assert_eq!(a.effective_concurrency(), 2);
        assert_eq!(a.level, Limit::Infinite);
        assert_eq!(a.page_requisites_level, Limit::Count(5));
        assert_eq!(a.max_content_length, -1);
        assert_eq!(e, Explicit::default());
    }

    #[test]
    fn flag_pairs_last_wins() {
        let (a, _) = parse(&["--1", "--no-video", "--igon", "--no-offsite-links", "x"]).unwrap();
        assert!(!a.recursive() && !a.video() && a.igon() && !a.offsite_links());
        let (a, _) = parse(&["--no-video", "--video", "--igon", "--igoff", "x"]).unwrap();
        assert!(a.video() && !a.igon());
    }

    #[test]
    fn options_after_urls_and_explicit_tracking() {
        let (a, e) = parse(&[
            "http://e.com/",
            "--concurrent",
            "3",
            "--delay=5-10",
            "--no-video",
        ])
        .unwrap();
        assert_eq!(a.effective_concurrency(), 3);
        assert!(e.concurrency && e.delay && e.video && !e.igsets);
        let (_, e) = parse(&["--no-global-igset", "x"]).unwrap();
        assert!(e.igsets);
    }

    #[test]
    fn bad_values_are_usage_errors() {
        for bad in [
            &["--concurrency", "0", "x"][..],
            &["--concurrent", "0", "x"],
            &["--warc-max-size", "0", "x"],
            &["--delay", "5-1", "x"],
            &["--level", "-1", "x"],
            &["--page-requisites-level", "abc", "x"],
            &["--max-content-length", "-2", "x"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            parse(&["--max-content-length", "-1", "x"])
                .unwrap()
                .0
                .max_content_length,
            -1
        );
    }

    #[test]
    fn gui_options() {
        let (a, _) = parse(&["--gui", "--gui-port=8080", "--no-browser"]).unwrap();
        assert!(a.gui && a.no_browser);
        assert_eq!(a.gui_port, 8080);
        let (a, _) = parse(&["--gui"]).unwrap();
        assert_eq!(a.gui_port, 0);
        for bad in [
            &["--gui", "http://e.com/"][..],
            &["--gui", "--input-file=list.txt"],
            &["--gui", "--resume", "--dir=d"],
            &["--gui-port=8080", "http://e.com/"],
            &["--no-browser", "http://e.com/"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn derive_is_on_unless_no_ia_derive() {
        let derive = |args: &[&str]| {
            let mut all = vec!["--upload-to-ia"];
            all.extend_from_slice(args);
            all.push("http://e.com/");
            !parse(&all).unwrap().0.ia.no_derive
        };
        assert!(derive(&[]));
        assert!(!derive(&["--no-ia-derive"]));
        // The old --ia-derive is still accepted; the last of the two wins.
        assert!(derive(&["--ia-derive"]));
        assert!(derive(&["--no-ia-derive", "--ia-derive"]));
        assert!(!derive(&["--ia-derive", "--no-ia-derive"]));
    }

    #[test]
    fn upload_only_options() {
        let (a, _) = parse(&["--upload-only", "--dir=d", "--ia-item=x"]).unwrap();
        assert!(a.upload_only && !a.upload_to_ia);
        for bad in [
            &["--upload-only"][..],
            &["--upload-only", "--dir=d", "http://e.com/"],
            &["--upload-only", "--dir=d", "--resume"],
            &["--upload-only", "--dir=d", "--gui"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn engine_args() {
        let e = parse_engine_args(r#"--no-skip-getaddrinfo --tries=5 --header "X-A: b c" --load-cookies /c.txt --no-warc-compression"#).unwrap();
        assert_eq!(e.tries, 5);
        assert_eq!(e.headers, vec![("X-A".into(), "b c".into())]);
        assert_eq!(e.load_cookies, vec!["/c.txt"]);
        assert!(!e.warc_compression);
        assert!(parse_engine_args("--youtube-dl").is_err());
        assert!(parse_engine_args("--tries").is_err());
        assert!(parse_engine_args("--header=nocolon").is_err());
        assert_eq!(parse_engine_args("").unwrap(), EngineArgs::default());
    }
}
