//! The on-disk URL queue, DIR/wpull.db.
//!
//! The schema is the one wpull 2.x-5.x used (url_strings + queued_urls), so
//! gs-dump-urls works on crawls made by any grab-site version, and crawls
//! started by the Python grab-site can be resumed.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Todo,
    InProgress,
    Done,
    Error,
    Skipped,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Todo => "todo",
            Status::InProgress => "in_progress",
            Status::Done => "done",
            Status::Error => "error",
            Status::Skipped => "skipped",
        }
    }

    pub const ALL: [&'static str; 5] = ["done", "error", "in_progress", "skipped", "todo"];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkType {
    Html,
    Css,
    Javascript,
    Media,
    Sitemap,
    File,
}

impl LinkType {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkType::Html => "html",
            LinkType::Css => "css",
            LinkType::Javascript => "javascript",
            LinkType::Media => "media",
            LinkType::Sitemap => "sitemap",
            LinkType::File => "file",
        }
    }

    pub fn parse(s: &str) -> Option<LinkType> {
        Some(match s {
            "html" => LinkType::Html,
            "css" => LinkType::Css,
            "javascript" => LinkType::Javascript,
            "media" => LinkType::Media,
            "sitemap" => LinkType::Sitemap,
            "file" => LinkType::File,
            _ => return None,
        })
    }
}

/// A URL taken from the queue to be fetched.
#[derive(Clone, Debug)]
pub struct QueuedUrl {
    pub id: i64,
    pub url: String,
    pub parent_url: Option<String>,
    pub root_url: Option<String>,
    pub level: u64,
    /// None for a link to a page; Some(n) for a page requisite n levels deep.
    pub inline_level: Option<u64>,
    pub link_type: Option<LinkType>,
    pub try_count: u64,
}

/// A URL to add to the queue.
#[derive(Clone, Debug)]
pub struct NewUrl {
    pub url: String,
    pub parent_url: Option<String>,
    pub root_url: Option<String>,
    pub level: u64,
    pub inline_level: Option<u64>,
    pub link_type: Option<LinkType>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS url_strings (
    id INTEGER NOT NULL PRIMARY KEY,
    url VARCHAR NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS queued_urls (
    id INTEGER NOT NULL PRIMARY KEY,
    url_string_id INTEGER NOT NULL UNIQUE REFERENCES url_strings (id),
    parent_url_string_id INTEGER REFERENCES url_strings (id),
    root_url_string_id INTEGER REFERENCES url_strings (id),
    status VARCHAR(11) NOT NULL DEFAULT 'todo',
    try_count INTEGER NOT NULL DEFAULT 0,
    level INTEGER NOT NULL DEFAULT 0,
    inline_level INTEGER,
    link_type VARCHAR(10),
    priority INTEGER NOT NULL DEFAULT 0,
    post_data VARCHAR,
    status_code INTEGER,
    filename VARCHAR
);
CREATE INDEX IF NOT EXISTS ix_queued_urls_status ON queued_urls (status);
";

pub struct UrlTable {
    conn: Connection,
}

impl UrlTable {
    pub fn open(path: &Path) -> rusqlite::Result<UrlTable> {
        let conn = Connection::open(path)?;
        // The queue can be rebuilt from nothing but a crash, so trade durability
        // on power loss for speed, as grab-site always has.
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=OFF;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(UrlTable { conn })
    }

    pub fn open_in_memory() -> rusqlite::Result<UrlTable> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(UrlTable { conn })
    }

    /// Add URLs that are not in the table yet. Returns the URLs that were added.
    pub fn add_many(&mut self, urls: &[NewUrl]) -> rusqlite::Result<Vec<String>> {
        let tx = self.conn.transaction()?;
        let mut added = Vec::new();
        {
            let this = UrlTableRef { conn: &tx };
            for u in urls {
                if this.add_one(u)? {
                    added.push(u.url.clone());
                }
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// Reset URLs left in progress by an interrupted run, so they are fetched again.
    /// Returns how many were reset.
    pub fn release_in_progress(&self) -> rusqlite::Result<usize> {
        self.conn.execute(
            "UPDATE queued_urls SET status = 'todo' WHERE status = 'in_progress'",
            [],
        )
    }

    /// Number of URLs with the given status.
    pub fn count(&self, status: Status) -> rusqlite::Result<u64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM queued_urls WHERE status = ?1",
            [status.as_str()],
            |r| r.get(0),
        )
    }

    /// Take the next URL to fetch and mark it in progress.
    pub fn check_out(&self) -> rusqlite::Result<Option<QueuedUrl>> {
        let row = self
            .conn
            .prepare_cached(
                "SELECT q.id, u.url, p.url, r.url, q.level, q.inline_level, q.link_type, q.try_count
                 FROM queued_urls q
                 JOIN url_strings u ON q.url_string_id = u.id
                 LEFT JOIN url_strings p ON q.parent_url_string_id = p.id
                 LEFT JOIN url_strings r ON q.root_url_string_id = r.id
                 WHERE q.status = 'todo'
                 ORDER BY q.id
                 LIMIT 1",
            )?
            .query_row([], |r| {
                Ok(QueuedUrl {
                    id: r.get(0)?,
                    url: r.get(1)?,
                    parent_url: r.get(2)?,
                    root_url: r.get(3)?,
                    level: r.get::<_, i64>(4)?.max(0) as u64,
                    inline_level: r.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
                    link_type: r.get::<_, Option<String>>(6)?.as_deref().and_then(LinkType::parse),
                    try_count: r.get::<_, i64>(7)?.max(0) as u64,
                })
            })
            .optional()?;
        if let Some(item) = &row {
            self.conn
                .prepare_cached("UPDATE queued_urls SET status = 'in_progress' WHERE id = ?1")?
                .execute([item.id])?;
        }
        Ok(row)
    }

    /// Record the outcome of fetching an item.
    pub fn check_in(
        &self,
        id: i64,
        status: Status,
        status_code: Option<u16>,
        increment_try: bool,
    ) -> rusqlite::Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE queued_urls SET status = ?2, status_code = ?3, try_count = try_count + ?4 WHERE id = ?1",
            )?
            .execute(params![id, status.as_str(), status_code, increment_try as i64])?;
        Ok(())
    }

    /// Put an item back at the end of the queue to be tried again.
    pub fn requeue_at_end(&self, id: i64, status_code: Option<u16>) -> rusqlite::Result<()> {
        // Moving the row to a new, highest id puts it behind everything queued so far.
        self.conn
            .prepare_cached(
                "UPDATE queued_urls SET status = 'todo', status_code = ?2, try_count = try_count + 1,
                 id = (SELECT MAX(id) + 1 FROM queued_urls) WHERE id = ?1",
            )?
            .execute(params![id, status_code])?;
        Ok(())
    }

    /// Mark a URL as already fetched (e.g. reached through a redirect), adding it if needed.
    /// Returns false if it was already in the table with another status.
    pub fn mark_fetched(
        &mut self,
        new: &NewUrl,
        status: Status,
        status_code: Option<u16>,
    ) -> rusqlite::Result<bool> {
        let tx = self.conn.transaction()?;
        let added = UrlTableRef { conn: &tx }.add_one(new)?;
        if added {
            let id = UrlTableRef { conn: &tx }.url_id(&new.url)?;
            tx.execute(
                "UPDATE queued_urls SET status = ?2, status_code = ?3, try_count = 1 WHERE url_string_id = ?1",
                params![id, status.as_str(), status_code],
            )?;
        }
        tx.commit()?;
        Ok(added)
    }

    /// The status of url, if it is in the table.
    pub fn status_of(&self, url: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT q.status FROM queued_urls q JOIN url_strings u ON q.url_string_id = u.id WHERE u.url = ?1",
                [url],
                |r| r.get(0),
            )
            .optional()
    }

    /// Set the status of url, which must already be in the table.
    pub fn set_status_by_url(
        &self,
        url: &str,
        status: Status,
        status_code: Option<u16>,
    ) -> rusqlite::Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE queued_urls SET status = ?2, status_code = ?3
                 WHERE url_string_id = (SELECT id FROM url_strings WHERE url = ?1)",
            )?
            .execute(params![url, status.as_str(), status_code])?;
        Ok(())
    }

    #[cfg(test)]
    fn url_string_id_for_test(&self, url: &str) -> i64 {
        UrlTableRef { conn: &self.conn }.url_id(url).unwrap()
    }
}

/// Operations shared by a plain connection and a transaction.
struct UrlTableRef<'a> {
    conn: &'a Connection,
}

impl UrlTableRef<'_> {
    fn url_id(&self, url: &str) -> rusqlite::Result<i64> {
        self.conn
            .prepare_cached("INSERT OR IGNORE INTO url_strings (url) VALUES (?1)")?
            .execute([url])?;
        self.conn
            .prepare_cached("SELECT id FROM url_strings WHERE url = ?1")?
            .query_row([url], |r| r.get(0))
    }

    fn add_one(&self, u: &NewUrl) -> rusqlite::Result<bool> {
        let id = self.url_id(&u.url)?;
        let parent = u
            .parent_url
            .as_deref()
            .map(|p| self.url_id(p))
            .transpose()?;
        let root = u.root_url.as_deref().map(|r| self.url_id(r)).transpose()?;
        let changed = self
            .conn
            .prepare_cached(
                "INSERT OR IGNORE INTO queued_urls
                 (url_string_id, parent_url_string_id, root_url_string_id, status, level, inline_level, link_type)
                 VALUES (?1, ?2, ?3, 'todo', ?4, ?5, ?6)",
            )?
            .execute(params![
                id,
                parent,
                root,
                u.level as i64,
                u.inline_level.map(|v| v as i64),
                u.link_type.map(LinkType::as_str),
            ])?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(url: &str) -> NewUrl {
        NewUrl {
            url: url.into(),
            parent_url: None,
            root_url: None,
            level: 0,
            inline_level: None,
            link_type: Some(LinkType::Html),
        }
    }

    #[test]
    fn add_check_out_and_check_in() {
        let mut t = UrlTable::open_in_memory().unwrap();
        let added = t
            .add_many(&[new("http://a/"), new("http://b/"), new("http://a/")])
            .unwrap();
        assert_eq!(added, vec!["http://a/", "http://b/"]);
        assert_eq!(t.count(Status::Todo).unwrap(), 2);
        let a = t.check_out().unwrap().unwrap();
        assert_eq!(a.url, "http://a/");
        assert_eq!(t.count(Status::InProgress).unwrap(), 1);
        t.check_in(a.id, Status::Done, Some(200), true).unwrap();
        assert_eq!(t.status_of("http://a/").unwrap().as_deref(), Some("done"));
        // Adding a URL that is done does not queue it again.
        assert!(t.add_many(&[new("http://a/")]).unwrap().is_empty());
    }

    #[test]
    fn requeue_goes_to_the_end() {
        let mut t = UrlTable::open_in_memory().unwrap();
        t.add_many(&[new("http://a/"), new("http://b/")]).unwrap();
        let a = t.check_out().unwrap().unwrap();
        t.requeue_at_end(a.id, Some(500)).unwrap();
        assert_eq!(t.check_out().unwrap().unwrap().url, "http://b/");
        let again = t.check_out().unwrap().unwrap();
        assert_eq!(again.url, "http://a/");
        assert_eq!(again.try_count, 1);
        assert!(t.check_out().unwrap().is_none());
    }

    #[test]
    fn release_in_progress_on_resume() {
        let mut t = UrlTable::open_in_memory().unwrap();
        t.add_many(&[new("http://a/")]).unwrap();
        t.check_out().unwrap().unwrap();
        assert_eq!(t.release_in_progress().unwrap(), 1);
        assert_eq!(t.count(Status::Todo).unwrap(), 1);
    }

    #[test]
    fn parent_and_inline_level_round_trip() {
        let mut t = UrlTable::open_in_memory().unwrap();
        let mut n = new("http://a/img.png");
        n.parent_url = Some("http://a/".into());
        n.root_url = Some("http://a/".into());
        n.inline_level = Some(1);
        n.level = 1;
        n.link_type = Some(LinkType::Media);
        t.add_many(&[n]).unwrap();
        let q = t.check_out().unwrap().unwrap();
        assert_eq!(q.parent_url.as_deref(), Some("http://a/"));
        assert_eq!(q.inline_level, Some(1));
        assert_eq!(q.link_type, Some(LinkType::Media));
        assert!(t.url_string_id_for_test("http://a/") > 0);
    }

    #[test]
    fn mark_fetched_only_adds_new_urls() {
        let mut t = UrlTable::open_in_memory().unwrap();
        assert!(
            t.mark_fetched(&new("http://r/"), Status::Done, Some(200))
                .unwrap()
        );
        assert_eq!(t.status_of("http://r/").unwrap().as_deref(), Some("done"));
        assert!(
            !t.mark_fetched(&new("http://r/"), Status::Done, Some(200))
                .unwrap()
        );
    }
}
