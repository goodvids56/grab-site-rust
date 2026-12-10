//! gs-dump-urls: print the URLs of one crawl status from a wpull.db file.

use std::io::Write;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};

/// Write every URL with the given status in the database at path to out, one per line.
pub fn dump_urls(path: &Path, status: &str, out: &mut dyn Write) -> anyhow::Result<()> {
    if !path.is_file() {
        anyhow::bail!("No such file: {}", path.display());
    }
    // Read-only, so SQLite can't create an empty file for a mistyped path.
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // Only the schema probe falls back: a missing table fails at prepare time.
    // Errors while reading rows are not schema mismatches.
    let mut stmt = match conn.prepare(
        // wpull 2.0+ (and grab-site 4) schema
        "SELECT url_strings.url FROM queued_urls \
         JOIN url_strings ON queued_urls.url_string_id = url_strings.id \
         WHERE status = ?1",
    ) {
        Ok(stmt) => stmt,
        // wpull 1.x schema
        Err(_) => conn.prepare(
            "SELECT url_strings.url FROM urls \
             JOIN url_strings ON urls.url_str_id = url_strings.id \
             WHERE status = ?1",
        )?,
    };
    let mut rows = stmt.query([status])?;
    while let Some(row) = rows.next()? {
        let url: String = row.get(0)?;
        writeln!(out, "{url}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wpull.db");
        {
            let mut t = crate::db::UrlTable::open(&path).unwrap();
            let n = |u: &str| crate::db::NewUrl {
                url: u.into(),
                parent_url: None,
                root_url: None,
                level: 0,
                inline_level: None,
                link_type: None,
            };
            t.add_many(&[n("http://a/"), n("http://b/")]).unwrap();
            let a = t.check_out().unwrap().unwrap();
            t.check_in(a.id, crate::db::Status::Done, Some(200), true)
                .unwrap();
        }
        let mut out = Vec::new();
        dump_urls(&path, "done", &mut out).unwrap();
        assert_eq!(out, b"http://a/\n");
        out.clear();
        dump_urls(&path, "todo", &mut out).unwrap();
        assert_eq!(out, b"http://b/\n");
    }

    #[test]
    fn wpull1_schema_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wpull.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE url_strings (id INTEGER PRIMARY KEY, url TEXT);
             CREATE TABLE urls (id INTEGER PRIMARY KEY, url_str_id INTEGER, status TEXT);
             INSERT INTO url_strings VALUES (1, 'http://old/');
             INSERT INTO urls VALUES (1, 1, 'todo');",
        )
        .unwrap();
        drop(conn);
        let mut out = Vec::new();
        dump_urls(&path, "todo", &mut out).unwrap();
        assert_eq!(out, b"http://old/\n");
    }

    #[test]
    fn missing_file_is_an_error_and_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.db");
        assert!(dump_urls(&path, "todo", &mut Vec::new()).is_err());
        assert!(!path.exists());
    }
}
