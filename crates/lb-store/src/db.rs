//! History, bookmarks and downloads in one SQLite file per profile.

use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub struct Db {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    /// Unix seconds.
    pub last_visit: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub folder: String,
    pub position: i64,
    pub created: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Download {
    pub id: i64,
    pub url: String,
    pub path: String,
    pub bytes: i64,
    pub total: i64,
    /// "running" | "done" | "failed" | "cancelled"
    pub state: String,
    pub started: i64,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("opening profile database {}", path.display()))?;

        // WAL keeps the UI thread from stalling behind a write, and
        // `synchronous = NORMAL` is the right trade for browsing data: a crash
        // can cost the last few visits, never the file.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let db = Self {
            conn: Mutex::new(conn),
        };
        db.migrate()?;
        Ok(db)
    }

    /// Open an in-memory database, for private windows and tests.
    pub fn open_memory() -> Result<Self> {
        let db = Self {
            conn: Mutex::new(Connection::open_in_memory()?),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.lock().execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS history (
                id          INTEGER PRIMARY KEY,
                url         TEXT NOT NULL UNIQUE,
                title       TEXT NOT NULL DEFAULT '',
                visit_count INTEGER NOT NULL DEFAULT 1,
                last_visit  INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS history_last_visit ON history(last_visit DESC);

            CREATE TABLE IF NOT EXISTS bookmarks (
                id       INTEGER PRIMARY KEY,
                url      TEXT NOT NULL,
                title    TEXT NOT NULL DEFAULT '',
                folder   TEXT NOT NULL DEFAULT '',
                position INTEGER NOT NULL DEFAULT 0,
                created  INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS bookmarks_folder ON bookmarks(folder, position);
            CREATE UNIQUE INDEX IF NOT EXISTS bookmarks_url ON bookmarks(url, folder);

            CREATE TABLE IF NOT EXISTS downloads (
                id      INTEGER PRIMARY KEY,
                url     TEXT NOT NULL,
                path    TEXT NOT NULL,
                bytes   INTEGER NOT NULL DEFAULT 0,
                total   INTEGER NOT NULL DEFAULT 0,
                state   TEXT NOT NULL DEFAULT 'running',
                started INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS session (
                id      INTEGER PRIMARY KEY CHECK (id = 1),
                payload TEXT NOT NULL
            );
            "#,
        )?;
        Ok(())
    }

    // ---- history ----

    /// Record a visit. Repeat visits bump the counter instead of adding a row,
    /// which keeps the omnibox ranking meaningful and the file small.
    pub fn record_visit(&self, url: &str, title: &str) -> Result<()> {
        if !worth_recording(url) {
            return Ok(());
        }
        self.conn.lock().execute(
            "INSERT INTO history (url, title, visit_count, last_visit)
                  VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET
                  visit_count = visit_count + 1,
                  last_visit  = excluded.last_visit,
                  title       = CASE WHEN excluded.title <> '' THEN excluded.title ELSE title END",
            params![url, title, now()],
        )?;
        Ok(())
    }

    pub fn recent_history(&self, limit: i64) -> Result<Vec<HistoryEntry>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, url, title, visit_count, last_visit
               FROM history ORDER BY last_visit DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([limit], row_to_history)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Omnibox suggestions: substring match on URL or title, ranked by how
    /// often and how recently the page was visited.
    pub fn search_history(&self, q: &str, limit: i64) -> Result<Vec<HistoryEntry>> {
        if q.trim().is_empty() {
            return Ok(Vec::new());
        }
        let needle = format!("%{}%", q.trim().replace('%', "\\%").replace('_', "\\_"));
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, url, title, visit_count, last_visit
               FROM history
              WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
              ORDER BY visit_count * 2 + (last_visit / 86400) DESC
              LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![needle, limit], row_to_history)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_history_entry(&self, id: i64) -> Result<()> {
        self.conn
            .lock()
            .execute("DELETE FROM history WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Clear history. `since` is unix seconds; `None` clears everything.
    pub fn clear_history(&self, since: Option<i64>) -> Result<usize> {
        let conn = self.conn.lock();
        let n = match since {
            Some(t) => conn.execute("DELETE FROM history WHERE last_visit >= ?1", [t])?,
            None => conn.execute("DELETE FROM history", [])?,
        };
        Ok(n)
    }

    // ---- bookmarks ----

    pub fn add_bookmark(&self, url: &str, title: &str, folder: &str) -> Result<i64> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO bookmarks (url, title, folder, position, created)
                  VALUES (?1, ?2, ?3, COALESCE((SELECT MAX(position)+1 FROM bookmarks WHERE folder = ?3), 0), ?4)
             ON CONFLICT(url, folder) DO UPDATE SET title = excluded.title",
            params![url, title, folder, now()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn remove_bookmark(&self, url: &str) -> Result<()> {
        self.conn
            .lock()
            .execute("DELETE FROM bookmarks WHERE url = ?1", [url])?;
        Ok(())
    }

    pub fn is_bookmarked(&self, url: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let found: Option<i64> = conn
            .query_row("SELECT id FROM bookmarks WHERE url = ?1", [url], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(found.is_some())
    }

    pub fn bookmarks(&self) -> Result<Vec<Bookmark>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, url, title, folder, position, created
               FROM bookmarks ORDER BY folder, position",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Bookmark {
                    id: r.get(0)?,
                    url: r.get(1)?,
                    title: r.get(2)?,
                    folder: r.get(3)?,
                    position: r.get(4)?,
                    created: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ---- downloads ----

    pub fn add_download(&self, url: &str, path: &str, total: i64) -> Result<i64> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO downloads (url, path, bytes, total, state, started)
             VALUES (?1, ?2, 0, ?3, 'running', ?4)",
            params![url, path, total, now()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn update_download(&self, id: i64, bytes: i64, state: &str) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE downloads SET bytes = ?2, state = ?3 WHERE id = ?1",
            params![id, bytes, state],
        )?;
        Ok(())
    }

    pub fn downloads(&self, limit: i64) -> Result<Vec<Download>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, url, path, bytes, total, state, started
               FROM downloads ORDER BY started DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([limit], |r| {
                Ok(Download {
                    id: r.get(0)?,
                    url: r.get(1)?,
                    path: r.get(2)?,
                    bytes: r.get(3)?,
                    total: r.get(4)?,
                    state: r.get(5)?,
                    started: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ---- session ----

    pub fn save_session(&self, payload: &str) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO session (id, payload) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET payload = excluded.payload",
            [payload],
        )?;
        Ok(())
    }

    pub fn load_session(&self) -> Result<Option<String>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row("SELECT payload FROM session WHERE id = 1", [], |r| r.get(0))
            .optional()?)
    }
}

fn row_to_history(r: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: r.get(0)?,
        url: r.get(1)?,
        title: r.get(2)?,
        visit_count: r.get(3)?,
        last_visit: r.get(4)?,
    })
}

/// Internal pages and blank tabs are noise in history.
fn worth_recording(url: &str) -> bool {
    !(url.is_empty()
        || url == "about:blank"
        || url.starts_with("lightbrowser://")
        || url.starts_with("data:")
        || url.starts_with("blob:"))
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_accumulate_instead_of_duplicating() {
        let db = Db::open_memory().unwrap();
        db.record_visit("https://example.com/", "Example").unwrap();
        db.record_visit("https://example.com/", "").unwrap();
        let h = db.recent_history(10).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].visit_count, 2);
        // An empty title on a later visit must not wipe the one we had.
        assert_eq!(h[0].title, "Example");
    }

    #[test]
    fn internal_pages_stay_out_of_history() {
        let db = Db::open_memory().unwrap();
        db.record_visit("lightbrowser://newtab", "New tab").unwrap();
        db.record_visit("about:blank", "").unwrap();
        assert!(db.recent_history(10).unwrap().is_empty());
    }

    #[test]
    fn history_search_matches_title_and_url() {
        let db = Db::open_memory().unwrap();
        db.record_visit("https://rust-lang.org/", "Rust").unwrap();
        db.record_visit("https://example.com/", "Other").unwrap();
        assert_eq!(db.search_history("rust", 10).unwrap().len(), 1);
        assert_eq!(db.search_history("Other", 10).unwrap().len(), 1);
        assert!(db.search_history("nothing-here", 10).unwrap().is_empty());
    }

    #[test]
    fn bookmarks_round_trip() {
        let db = Db::open_memory().unwrap();
        db.add_bookmark("https://a.test/", "A", "").unwrap();
        assert!(db.is_bookmarked("https://a.test/").unwrap());
        db.remove_bookmark("https://a.test/").unwrap();
        assert!(!db.is_bookmarked("https://a.test/").unwrap());
    }
}
