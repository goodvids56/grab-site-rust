//! Link extraction from HTML, CSS, XML sitemaps and robots.txt.
//!
//! Links are either *inline* (page requisites: images, stylesheets, scripts,
//! frames), which are fetched to render the page, or *linked* (pages the page
//! links to), which are followed when crawling recursively.

use std::cell::RefCell;
use std::sync::LazyLock;

use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use regex::Regex;

use crate::db::LinkType;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// As found in the document, not yet resolved.
    pub href: String,
    pub inline: bool,
    pub link_type: LinkType,
}

impl Link {
    fn new(href: &str, inline: bool, link_type: LinkType) -> Link {
        Link {
            href: href.to_string(),
            inline,
            link_type,
        }
    }
}

/// The links of a document, and the base URL set by <base href>, if any.
#[derive(Debug, Default)]
pub struct Extracted {
    pub base: Option<String>,
    pub links: Vec<Link>,
}

/// What kind of document a response is, for choosing a scraper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocKind {
    Html,
    Css,
    Sitemap,
    Robots,
}

/// Decide how to scrape a response, from its Content-Type, URL path, how it
/// was linked, and the first bytes of the body.
pub fn doc_kind(
    content_type: Option<&str>,
    path: &str,
    link_type: Option<LinkType>,
    body: &[u8],
) -> Option<DocKind> {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let mime = ct.split(';').next().unwrap_or("").trim();
    let lower_path = path.to_ascii_lowercase();
    let head = &body[..body.len().min(1024)];
    let head_lower = String::from_utf8_lossy(head).to_ascii_lowercase();
    let head_trimmed = head_lower.trim_start_matches('\u{feff}').trim_start();

    if lower_path == "/robots.txt" {
        return Some(DocKind::Robots);
    }
    let looks_like_sitemap = head_lower.contains("<urlset") || head_lower.contains("<sitemapindex");
    if (link_type == Some(LinkType::Sitemap)
        || mime.contains("xml")
        || lower_path.ends_with(".xml"))
        && looks_like_sitemap
    {
        return Some(DocKind::Sitemap);
    }
    if mime == "text/html" || mime == "application/xhtml+xml" {
        return Some(DocKind::Html);
    }
    if mime == "text/css" {
        return Some(DocKind::Css);
    }
    let neutral = mime.is_empty() || mime == "text/plain" || mime == "application/octet-stream";
    if neutral {
        if lower_path.ends_with(".css") || link_type == Some(LinkType::Css) {
            return Some(DocKind::Css);
        }
        if head_trimmed.starts_with("<!doctype html") || head_trimmed.starts_with("<html") {
            return Some(DocKind::Html);
        }
    }
    None
}

pub fn extract(kind: DocKind, body: &[u8]) -> Extracted {
    let text = decode(body);
    match kind {
        DocKind::Html => extract_html(&text),
        DocKind::Css => Extracted {
            base: None,
            links: extract_css(&text),
        },
        DocKind::Sitemap => Extracted {
            base: None,
            links: extract_sitemap(&text),
        },
        DocKind::Robots => Extracted {
            base: None,
            links: extract_robots(&text),
        },
    }
}

/// Bytes as text. URLs are almost always ASCII, so invalid UTF-8 is replaced
/// rather than detecting the page's encoding.
fn decode(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

// ---- HTML ----

#[derive(Default)]
struct HtmlState {
    out: Extracted,
    in_style: bool,
    style_text: String,
}

struct HtmlSink {
    state: RefCell<HtmlState>,
}

fn attr<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|a| &*a.name.local == name)
        .map(|a| &*a.value)
}

/// The URLs in a srcset attribute ("a.png 1x, b.png 2x").
fn srcset_urls(value: &str) -> Vec<&str> {
    value
        .split(',')
        .filter_map(|candidate| candidate.split_whitespace().next())
        .filter(|u| !u.is_empty())
        .collect()
}

static META_REFRESH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^\s*[0-9.]*\s*[;,]?\s*(?:url\s*=\s*)?['"]?([^'"]+)['"]?\s*$"#).unwrap()
});

impl HtmlSink {
    fn start_tag(&self, tag: &Tag) -> TokenSinkResult<()> {
        let mut st = self.state.borrow_mut();
        let links = &mut st.out.links;
        let name = &*tag.name;
        let push = |links: &mut Vec<Link>, attr_name: &str, inline: bool, lt: LinkType| {
            if let Some(v) = attr(tag, attr_name) {
                links.push(Link::new(v, inline, lt));
            }
        };
        match name {
            "a" | "area" => push(links, "href", false, LinkType::Html),
            "link" => {
                let rel = attr(tag, "rel").unwrap_or("").to_ascii_lowercase();
                let rels: Vec<&str> = rel.split_whitespace().collect();
                if rels.contains(&"stylesheet") {
                    push(links, "href", true, LinkType::Css);
                } else if rels.iter().any(|r| {
                    matches!(
                        *r,
                        "icon"
                            | "apple-touch-icon"
                            | "apple-touch-icon-precomposed"
                            | "preload"
                            | "modulepreload"
                            | "manifest"
                            | "image_src"
                            | "mask-icon"
                    )
                }) {
                    push(links, "href", true, LinkType::Media);
                } else {
                    push(links, "href", false, LinkType::Html);
                }
            }
            "img" => {
                for a in ["src", "lowsrc", "data-src"] {
                    push(links, a, true, LinkType::Media);
                }
                for a in ["srcset", "data-srcset"] {
                    if let Some(v) = attr(tag, a) {
                        for u in srcset_urls(v) {
                            links.push(Link::new(u, true, LinkType::Media));
                        }
                    }
                }
            }
            "source" => {
                push(links, "src", true, LinkType::Media);
                if let Some(v) = attr(tag, "srcset") {
                    for u in srcset_urls(v) {
                        links.push(Link::new(u, true, LinkType::Media));
                    }
                }
            }
            "script" => push(links, "src", true, LinkType::Javascript),
            "iframe" | "frame" => push(links, "src", true, LinkType::Html),
            "embed" | "audio" | "track" => push(links, "src", true, LinkType::Media),
            "video" => {
                push(links, "src", true, LinkType::Media);
                push(links, "poster", true, LinkType::Media);
            }
            "object" => push(links, "data", true, LinkType::Media),
            "input" => {
                if attr(tag, "type").is_some_and(|t| t.eq_ignore_ascii_case("image")) {
                    push(links, "src", true, LinkType::Media);
                }
            }
            "body" | "table" | "td" | "th" => push(links, "background", true, LinkType::Media),
            "meta" => {
                let refresh =
                    attr(tag, "http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh"));
                if refresh {
                    if let Some(c) = attr(tag, "content").and_then(|c| META_REFRESH.captures(c)) {
                        links.push(Link::new(c[1].trim(), false, LinkType::Html));
                    }
                }
            }
            "base" if st.out.base.is_none() => {
                st.out.base = attr(tag, "href").map(String::from);
            }
            _ => {}
        }
        if let Some(style) = attr(tag, "style") {
            let css = extract_css(style);
            st.out.links.extend(css);
        }
        if tag.self_closing {
            return TokenSinkResult::Continue;
        }
        // The tokenizer alone doesn't know which elements hold raw text; the
        // tree builder normally tells it. Without this, "<" in a script would
        // start a bogus tag.
        match name {
            "style" => {
                st.in_style = true;
                st.style_text.clear();
                TokenSinkResult::RawData(RawKind::Rawtext)
            }
            "script" => TokenSinkResult::RawData(RawKind::ScriptData),
            "xmp" | "iframe" | "noembed" | "noframes" => TokenSinkResult::RawData(RawKind::Rawtext),
            "textarea" | "title" => TokenSinkResult::RawData(RawKind::Rcdata),
            "plaintext" => TokenSinkResult::Plaintext,
            _ => TokenSinkResult::Continue,
        }
    }
}

impl TokenSink for HtmlSink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => match tag.kind {
                TagKind::StartTag => return self.start_tag(&tag),
                TagKind::EndTag => {
                    let mut st = self.state.borrow_mut();
                    if &*tag.name == "style" && st.in_style {
                        st.in_style = false;
                        let css = extract_css(&st.style_text);
                        st.out.links.extend(css);
                        st.style_text.clear();
                    }
                }
            },
            Token::CharacterTokens(text) => {
                let mut st = self.state.borrow_mut();
                if st.in_style {
                    st.style_text.push_str(&text);
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

pub fn extract_html(text: &str) -> Extracted {
    let sink = HtmlSink {
        state: RefCell::new(HtmlState::default()),
    };
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let queue = BufferQueue::default();
    queue.push_back(text.into());
    let _ = tokenizer.feed(&queue);
    tokenizer.end();
    let state = tokenizer.sink.state.into_inner();
    let mut out = state.out;
    out.links.retain(|l| !l.href.trim().is_empty());
    out
}

// ---- CSS ----

static CSS_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/").unwrap());
static CSS_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s]*))\s*\)"#).unwrap());
static CSS_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)@import\s+(?:"([^"]*)"|'([^']*)')"#).unwrap());

pub fn extract_css(text: &str) -> Vec<Link> {
    let text = CSS_COMMENT.replace_all(text, "");
    let mut links = Vec::new();
    for c in CSS_IMPORT.captures_iter(&text) {
        let href = c.get(1).or(c.get(2)).map(|m| m.as_str()).unwrap_or("");
        links.push(Link::new(href, true, LinkType::Css));
    }
    for c in CSS_URL.captures_iter(&text) {
        let href = c
            .get(1)
            .or(c.get(2))
            .or(c.get(3))
            .map(|m| m.as_str())
            .unwrap_or("");
        let lt = if href
            .to_ascii_lowercase()
            .split('?')
            .next()
            .unwrap_or("")
            .ends_with(".css")
        {
            LinkType::Css
        } else {
            LinkType::Media
        };
        links.push(Link::new(href, true, lt));
    }
    links.retain(|l| !l.href.trim().is_empty());
    links
}

// ---- Sitemaps and robots.txt ----

static SITEMAP_LOC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<loc>\s*(.*?)\s*</loc>").unwrap());

fn xml_unescape(s: &str) -> String {
    let s = s.trim();
    let s = s
        .strip_prefix("<![CDATA[")
        .and_then(|x| x.strip_suffix("]]>"))
        .unwrap_or(s);
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub fn extract_sitemap(text: &str) -> Vec<Link> {
    let is_index = text.to_ascii_lowercase().contains("<sitemapindex");
    let lt = if is_index {
        LinkType::Sitemap
    } else {
        LinkType::Html
    };
    SITEMAP_LOC
        .captures_iter(text)
        .map(|c| Link {
            href: xml_unescape(&c[1]),
            inline: false,
            link_type: lt,
        })
        .filter(|l| !l.href.is_empty())
        .collect()
}

static ROBOTS_SITEMAP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^\s*sitemap\s*:\s*(\S+)").unwrap());

pub fn extract_robots(text: &str) -> Vec<Link> {
    ROBOTS_SITEMAP
        .captures_iter(text)
        .map(|c| Link::new(&c[1], false, LinkType::Sitemap))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hrefs(links: &[Link]) -> Vec<(&str, bool)> {
        links.iter().map(|l| (l.href.as_str(), l.inline)).collect()
    }

    #[test]
    fn html_links_and_requisites() {
        let html = r#"<!doctype html><html><head>
            <base href="http://base.example/dir/">
            <link rel="stylesheet" href="s.css"><link rel="canonical" href="/canon">
            <link rel="icon" href="/fav.ico">
            <style>body { background: url('bg.png') } @import "imp.css";</style>
            <script src="app.js"></script>
            <script>if (a < b) { document.write("<a href='no.html'>") }</script>
            <meta http-equiv="refresh" content="5; URL='/next'">
            </head><body background="b.gif">
            <a href="page2.html?a=1&amp;b=2">two</a> <area href="area.html">
            <img src="i.png" srcset="i1.png 1x, i2.png 2x"><iframe src="frame.html"></iframe>
            <div style="background-image:url(div.png)"></div>
            <video poster="p.jpg"><source src="v.mp4"></video>
            <input type="image" src="btn.png"><input type="text" src="nope.png">
            <textarea><a href="textarea.html"></textarea>
            </body></html>"#;
        let ex = extract_html(html);
        assert_eq!(ex.base.as_deref(), Some("http://base.example/dir/"));
        let got = hrefs(&ex.links);
        for expected in [
            ("s.css", true),
            ("/canon", false),
            ("/fav.ico", true),
            ("bg.png", true),
            ("imp.css", true),
            ("app.js", true),
            ("/next", false),
            ("b.gif", true),
            ("page2.html?a=1&b=2", false),
            ("area.html", false),
            ("i.png", true),
            ("i1.png", true),
            ("i2.png", true),
            ("frame.html", true),
            ("div.png", true),
            ("p.jpg", true),
            ("v.mp4", true),
            ("btn.png", true),
        ] {
            assert!(got.contains(&expected), "missing {expected:?} in {got:?}");
        }
        for href in ["no.html", "nope.png", "textarea.html"] {
            assert!(!got.iter().any(|(h, _)| *h == href), "unexpected {href}");
        }
    }

    #[test]
    fn css_links() {
        let links = extract_css(
            r#"/* url(commented.png) */ @import url("a.css"); @import 'b.css'; x { src: url( font.woff ) }"#,
        );
        let got = hrefs(&links);
        assert!(got.contains(&("a.css", true)));
        assert!(got.contains(&("b.css", true)));
        assert!(got.contains(&("font.woff", true)));
        assert!(!got.iter().any(|(h, _)| h.contains("commented")));
        assert_eq!(
            links.iter().find(|l| l.href == "a.css").unwrap().link_type,
            LinkType::Css
        );
    }

    #[test]
    fn sitemaps() {
        let urlset = "<urlset><url><loc> http://e.com/a?x=1&amp;y=2 </loc></url></urlset>";
        let links = extract_sitemap(urlset);
        assert_eq!(links[0].href, "http://e.com/a?x=1&y=2");
        assert_eq!(links[0].link_type, LinkType::Html);
        let index =
            "<sitemapindex><sitemap><loc>http://e.com/s2.xml</loc></sitemap></sitemapindex>";
        assert_eq!(extract_sitemap(index)[0].link_type, LinkType::Sitemap);
        let robots = "User-agent: *\nDisallow: /x\nSitemap: http://e.com/sm.xml\n";
        assert_eq!(extract_robots(robots)[0].href, "http://e.com/sm.xml");
    }

    #[test]
    fn kinds() {
        assert_eq!(
            doc_kind(Some("text/html; charset=utf-8"), "/", None, b""),
            Some(DocKind::Html)
        );
        assert_eq!(
            doc_kind(Some("TEXT/CSS"), "/x", None, b""),
            Some(DocKind::Css)
        );
        assert_eq!(doc_kind(None, "/x.css", None, b""), Some(DocKind::Css));
        assert_eq!(
            doc_kind(None, "/x", None, b"  <!DOCTYPE html><p>"),
            Some(DocKind::Html)
        );
        assert_eq!(
            doc_kind(
                Some("application/xml"),
                "/sitemap.xml",
                None,
                b"<?xml?><urlset>"
            ),
            Some(DocKind::Sitemap)
        );
        assert_eq!(
            doc_kind(Some("text/plain"), "/robots.txt", None, b""),
            Some(DocKind::Robots)
        );
        assert_eq!(doc_kind(Some("image/png"), "/x.png", None, b"<html>"), None);
        assert_eq!(
            doc_kind(Some("application/xml"), "/feed.xml", None, b"<rss>"),
            None
        );
    }
}
