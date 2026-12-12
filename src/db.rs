//! Local copy of the cloud's tree (SQLite). Every listing is answered from
//! here, so the file manager never waits for the network.

use crate::backend::{Change, RemoteItem};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::path::Path;

pub struct Db {
    conn: Connection,
}

/// A child as it shows in the local folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    /// Name in the local folder: unique among its siblings, no `/`.
    pub local_name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub mtime: Option<String>,
    pub mime: String,
    pub state: String,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS items(
    id     TEXT PRIMARY KEY,
    parent TEXT,
    name   TEXT NOT NULL,
    is_dir INTEGER NOT NULL,
    size   INTEGER,
    mtime  TEXT,
    md5    TEXT,
    mime   TEXT NOT NULL,
    -- 'local': exists only on this computer (temporary and lock files)
    state  TEXT NOT NULL DEFAULT 'online'
);
-- Files changed here that still have to go to the cloud. `base` is the cloud
-- version the change started from (to spot changes made on both sides).
DROP TABLE IF EXISTS hidden;
CREATE TABLE IF NOT EXISTS uploads(
    id       TEXT PRIMARY KEY,
    base     TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_try INTEGER NOT NULL DEFAULT 0
);
-- 'Keep on this device' (here = 1) or 'Free up space' (here = 0) chosen for
-- an item and everything under it; the nearest choice up the tree wins.
CREATE TABLE IF NOT EXISTS keep(id TEXT PRIMARY KEY, here INTEGER NOT NULL);
-- Backed-up PC folders: what each path was at the last pass (local size and
-- time, cloud version), to tell which side changed. gone = 1: deleted here in
-- a 'delete only here' backup, so the cloud copy is left alone.
CREATE TABLE IF NOT EXISTS backup_files(
    backup  TEXT NOT NULL,
    rel     TEXT NOT NULL,
    id      TEXT NOT NULL,
    is_dir  INTEGER NOT NULL,
    size    INTEGER NOT NULL,
    mtime   INTEGER NOT NULL,
    version TEXT NOT NULL,
    gone    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(backup, rel)
);
CREATE INDEX IF NOT EXISTS backup_files_id ON backup_files(id);
CREATE INDEX IF NOT EXISTS items_parent ON items(parent, name);
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

/// What a backed-up path was at the last pass.
#[derive(Debug, Clone, PartialEq)]
pub struct BackupRec {
    pub id: String,
    pub is_dir: bool,
    pub size: u64,
    /// Local modification time, nanoseconds.
    pub mtime: i64,
    /// Cloud version (`version_of`).
    pub version: String,
    pub gone: bool,
}

/// A cloud name as a file name: `/` cannot appear in a Linux file name, so it
/// becomes the full-width slash (as rclone does).
pub fn sanitize(name: &str) -> String {
    let s = name.replace('/', "\u{FF0F}");
    match s.as_str() {
        "" => "_".into(),
        "." => "\u{FF0E}".into(),
        ".." => "\u{FF0E}\u{FF0E}".into(),
        _ => s,
    }
}

/// `report.pdf` → `report (2).pdf`.
fn numbered(name: &str, n: usize) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({n}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({n})"),
    }
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    #[allow(dead_code)] // used by tests and the FUSE layer (E1)
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn begin(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN")?;
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    pub fn rollback(&self) {
        let _ = self.conn.execute_batch("ROLLBACK");
    }

    pub fn clear_items(&self) -> Result<()> {
        self.conn
            .execute("DELETE FROM items WHERE state != 'local'", [])?;
        Ok(())
    }

    /// Inserts or updates an item; a trashed item leaves the tree.
    /// The local state (cached, pinned…) survives remote updates.
    pub fn upsert(&self, it: &RemoteItem) -> Result<()> {
        if it.trashed {
            return self.remove(&it.id);
        }
        self.conn.execute(
            "INSERT INTO items(id, parent, name, is_dir, size, mtime, md5, mime)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET parent = excluded.parent, name = excluded.name,
                 is_dir = excluded.is_dir, size = excluded.size, mtime = excluded.mtime,
                 md5 = excluded.md5, mime = excluded.mime",
            params![
                it.id,
                it.parent,
                it.name,
                it.is_dir,
                it.size.map(|s| s as i64),
                it.mtime,
                it.md5,
                it.mime
            ],
        )?;
        Ok(())
    }

    /// Removes an item and everything under it.
    pub fn remove(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "WITH RECURSIVE sub(id) AS (
                 SELECT ?1 UNION SELECT items.id FROM items JOIN sub ON items.parent = sub.id
             ) DELETE FROM items WHERE id IN sub",
            [id],
        )?;
        Ok(())
    }

    pub fn apply(&self, change: &Change) -> Result<()> {
        match change {
            Change::Upsert(it) => self.upsert(it),
            Change::Removed(id) => self.remove(id),
        }
    }

    #[allow(dead_code)] // used by tests and the FUSE layer (E1)
    pub fn get(&self, id: &str) -> Result<Option<RemoteItem>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, parent, name, is_dir, size, mtime, md5, mime FROM items WHERE id = ?1",
                [id],
                |r| {
                    Ok(RemoteItem {
                        id: r.get(0)?,
                        parent: r.get(1)?,
                        name: r.get(2)?,
                        is_dir: r.get(3)?,
                        size: r.get::<_, Option<i64>>(4)?.map(|s| s as u64),
                        mtime: r.get(5)?,
                        md5: r.get(6)?,
                        mime: r.get(7)?,
                        trashed: false,
                    })
                },
            )
            .optional()?)
    }

    /// Children of a folder with their local names. Siblings with the same
    /// name (allowed in Drive) get " (2)", " (3)"… in a stable order (by id).
    pub fn children(&self, parent: &str) -> Result<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, is_dir, size, mtime, mime, state FROM items
             WHERE parent = ?1 ORDER BY name, id",
        )?;
        let rows = stmt.query_map([parent], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut out = Vec::new();
        for row in rows {
            let (id, name, is_dir, size, mtime, mime, state) = row?;
            let mut base = sanitize(&name);
            if crate::backend::is_online_document(&mime, is_dir) {
                base.push_str(".desktop");
            }
            let n = seen.entry(base.clone()).or_insert(0);
            *n += 1;
            let local_name = if *n == 1 { base } else { numbered(&base, *n) };
            out.push(Entry {
                id,
                local_name,
                is_dir,
                size: size.map(|s| s as u64),
                mtime,
                mime,
                state,
            });
        }
        Ok(out)
    }

    /// Finds the id of a path such as `Documentos/2026/notas.txt` under `root`.
    pub fn resolve(&self, root: &str, path: &str) -> Result<Option<Entry>> {
        let mut current = Entry {
            id: root.to_string(),
            local_name: String::new(),
            is_dir: true,
            size: None,
            mtime: None,
            mime: String::new(),
            state: "online".into(),
        };
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if !current.is_dir {
                return Ok(None);
            }
            match self
                .children(&current.id)?
                .into_iter()
                .find(|e| e.local_name == part)
            {
                Some(e) => current = e,
                None => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    /// A file or folder that exists only on this computer.
    pub fn insert_local(&self, parent: &str, name: &str, is_dir: bool) -> Result<String> {
        let mut rnd = [0u8; 8];
        std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut rnd)?;
        let id = format!(
            "local:{}",
            rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        self.conn.execute(
            "INSERT INTO items(id, parent, name, is_dir, size, mime, state)
             VALUES (?1, ?2, ?3, ?4, 0, 'application/octet-stream', 'local')",
            params![id, parent, name, is_dir],
        )?;
        Ok(id)
    }

    pub fn is_local(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT state = 'local' FROM items WHERE id = ?1",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Renames or moves an item here (local-only items, or the cloud's answer
    /// arriving later).
    pub fn move_item(&self, id: &str, parent: &str, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE items SET parent = ?2, name = ?3 WHERE id = ?1",
            params![id, parent, name],
        )?;
        Ok(())
    }

    /// A local item now exists in the cloud under another id.
    pub fn replace_id(&self, old: &str, new: &RemoteItem) -> Result<()> {
        self.conn
            .execute("DELETE FROM items WHERE id = ?1", [old])?;
        self.conn.execute(
            "UPDATE uploads SET id = ?2 WHERE id = ?1",
            params![old, new.id],
        )?;
        self.upsert(new)
    }

    /// Asks for an upload; keeps the oldest base if one is already waiting.
    pub fn queue_upload(&self, id: &str, base: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO uploads(id, base) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET next_try = 0",
            params![id, base],
        )?;
        Ok(())
    }

    /// The next upload due at `now`: (id, base, attempts).
    pub fn next_upload(&self, now: u64, skip: &[String]) -> Result<Option<(String, String, u32)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, base, attempts FROM uploads WHERE next_try <= ?1 ORDER BY next_try, id",
        )?;
        let rows = stmt.query_map([now as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)?,
            ))
        })?;
        for row in rows {
            let row = row?;
            if !skip.contains(&row.0) {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    /// The cloud version a queued change started from.
    pub fn queued_base(&self, id: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row("SELECT base FROM uploads WHERE id = ?1", [id], |r| r.get(0))
            .optional()?)
    }

    pub fn upload_done(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM uploads WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn upload_failed(&self, id: &str, next_try: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE uploads SET attempts = attempts + 1, next_try = ?2 WHERE id = ?1",
            params![id, next_try as i64],
        )?;
        Ok(())
    }

    /// Ids of the files at or under `id` (for "free up space" on a folder).
    pub fn files_under(&self, id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "WITH RECURSIVE sub(id) AS (
                 SELECT ?1 UNION ALL SELECT items.id FROM items JOIN sub ON items.parent = sub.id
             )
             SELECT id FROM items WHERE id IN sub AND is_dir = 0",
        )?;
        let ids = stmt
            .query_map([id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    /// Records "keep on this device" (`Some(true)`), "free up space"
    /// (`Some(false)`) or the account's default (`None`) for an item. Choices
    /// made before for items inside it are dropped: the new one covers them.
    pub fn set_keep(&self, id: &str, here: Option<bool>) -> Result<()> {
        self.conn.execute(
            "WITH RECURSIVE sub(id) AS (
                 SELECT id FROM items WHERE parent = ?1
                 UNION ALL SELECT items.id FROM items JOIN sub ON items.parent = sub.id
             ) DELETE FROM keep WHERE id IN sub",
            [id],
        )?;
        match here {
            Some(h) => self.conn.execute(
                "INSERT INTO keep(id, here) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET here = excluded.here",
                params![id, h],
            )?,
            None => self.conn.execute("DELETE FROM keep WHERE id = ?1", [id])?,
        };
        Ok(())
    }

    /// The choice that applies to an item: its own or the nearest folder's.
    pub fn keep_of(&self, id: &str) -> Result<Option<bool>> {
        Ok(self
            .conn
            .query_row(
                "WITH RECURSIVE up(id, parent, depth) AS (
                     SELECT id, parent, 0 FROM items WHERE id = ?1
                     UNION ALL SELECT items.id, items.parent, up.depth + 1
                         FROM items JOIN up ON items.id = up.parent
                 )
                 SELECT keep.here FROM up JOIN keep ON keep.id = up.id ORDER BY up.depth LIMIT 1",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .optional()?)
    }

    /// Cloud files that should be on this computer: everything (`all`) or
    /// what was kept, minus what was freed.
    pub fn wanted_files(&self, all: bool) -> Result<Vec<RemoteItem>> {
        let keep: HashMap<String, bool> = {
            let mut stmt = self.conn.prepare("SELECT id, here FROM keep")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        if !all && !keep.values().any(|h| *h) {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, parent, name, is_dir, size, mtime, md5, mime FROM items WHERE state != 'local'",
        )?;
        let items: Vec<RemoteItem> = stmt
            .query_map([], |r| {
                Ok(RemoteItem {
                    id: r.get(0)?,
                    parent: r.get(1)?,
                    name: r.get(2)?,
                    is_dir: r.get(3)?,
                    size: r.get::<_, Option<i64>>(4)?.map(|s| s as u64),
                    mtime: r.get(5)?,
                    md5: r.get(6)?,
                    mime: r.get(7)?,
                    trashed: false,
                })
            })?
            .collect::<Result<_, _>>()?;
        let parent: HashMap<&str, Option<&str>> = items
            .iter()
            .map(|i| (i.id.as_str(), i.parent.as_deref()))
            .collect();
        // The decision for each folder, filled in as the walk meets it.
        let mut decided: HashMap<&str, bool> = HashMap::new();
        let mut wanted = Vec::new();
        for item in items.iter().filter(|i| !i.is_dir) {
            let mut path = Vec::new();
            let mut cur = Some(item.id.as_str());
            let mut here = all;
            while let Some(id) = cur {
                if let Some(h) = keep.get(id).or_else(|| decided.get(id)) {
                    here = *h;
                    break;
                }
                path.push(id);
                cur = parent.get(id).copied().flatten();
            }
            for id in path {
                decided.insert(id, here);
            }
            if here {
                wanted.push(item.clone());
            }
        }
        Ok(wanted)
    }

    pub fn backup_records(&self, backup: &str) -> Result<HashMap<String, BackupRec>> {
        let mut stmt = self.conn.prepare(
            "SELECT rel, id, is_dir, size, mtime, version, gone FROM backup_files WHERE backup = ?1",
        )?;
        let rows = stmt.query_map([backup], |r| {
            Ok((
                r.get::<_, String>(0)?,
                BackupRec {
                    id: r.get(1)?,
                    is_dir: r.get(2)?,
                    size: r.get::<_, i64>(3)? as u64,
                    mtime: r.get(4)?,
                    version: r.get(5)?,
                    gone: r.get(6)?,
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn backup_put(&self, backup: &str, rel: &str, rec: &BackupRec) -> Result<()> {
        self.conn.execute(
            "INSERT INTO backup_files(backup, rel, id, is_dir, size, mtime, version, gone)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(backup, rel) DO UPDATE SET id = excluded.id, is_dir = excluded.is_dir,
                 size = excluded.size, mtime = excluded.mtime, version = excluded.version,
                 gone = excluded.gone",
            params![
                backup,
                rel,
                rec.id,
                rec.is_dir,
                rec.size as i64,
                rec.mtime,
                rec.version,
                rec.gone
            ],
        )?;
        Ok(())
    }

    pub fn backup_del(&self, backup: &str, rel: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM backup_files WHERE backup = ?1 AND rel = ?2",
            params![backup, rel],
        )?;
        Ok(())
    }

    /// Forgets a backup (it was removed from the list).
    pub fn backup_clear(&self, backup: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM backup_files WHERE backup = ?1", [backup])?;
        Ok(())
    }

    /// Cloud ids of every backed-up item: the backup keeps them on the PC
    /// itself, so the cloud folder never needs a second copy.
    pub fn backup_ids(&self) -> Result<std::collections::HashSet<String>> {
        let mut st = self.conn.prepare("SELECT id FROM backup_files")?;
        let ids = st
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// The backup record of a cloud item, if it belongs to one: (backup, rel, gone).
    pub fn backup_of_id(&self, id: &str) -> Result<Option<(String, String, bool)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT backup, rel, gone FROM backup_files WHERE id = ?1 LIMIT 1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    /// Failed upload attempts of a queued change (0 when not queued).
    pub fn upload_attempts(&self, id: &str) -> Result<u32> {
        Ok(self
            .conn
            .query_row("SELECT attempts FROM uploads WHERE id = ?1", [id], |r| {
                r.get::<_, u32>(0)
            })
            .optional()?
            .unwrap_or(0))
    }

    /// Queued changes that already failed a few times.
    pub fn failing_uploads(&self) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM uploads WHERE attempts >= 2",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    pub fn pending_uploads(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM uploads", [], |r| r.get::<_, i64>(0))?
            as u64)
    }

    /// Items reachable from `root`: (folders, files, bytes).
    pub fn totals(&self, root: &str) -> Result<(u64, u64, u64)> {
        Ok(self.conn.query_row(
            "WITH RECURSIVE sub(id) AS (
                 SELECT id FROM items WHERE parent = ?1
                 UNION ALL SELECT items.id FROM items JOIN sub ON items.parent = sub.id
             )
             SELECT COALESCE(SUM(is_dir), 0), COALESCE(SUM(1 - is_dir), 0), COALESCE(SUM(size), 0)
             FROM items WHERE id IN sub",
            [root],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                ))
            },
        )?)
    }

    #[allow(dead_code)] // used by tests and the FUSE layer (E1)
    pub fn count(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))? as u64)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn item(id: &str, parent: &str, name: &str, is_dir: bool) -> RemoteItem {
        RemoteItem {
            id: id.into(),
            name: name.into(),
            parent: Some(parent.into()),
            is_dir,
            size: if is_dir { None } else { Some(10) },
            mtime: None,
            md5: None,
            mime: if is_dir {
                "application/vnd.google-apps.folder".into()
            } else {
                "text/plain".into()
            },
            trashed: false,
        }
    }

    #[test]
    fn freeing_a_folder_reaches_every_file() {
        let db = Db::open_in_memory().unwrap();
        db.upsert(&item("d", "r", "Docs", true)).unwrap();
        db.upsert(&item("e", "d", "Old", true)).unwrap();
        db.upsert(&item("a", "d", "a.txt", false)).unwrap();
        db.upsert(&item("b", "e", "b.txt", false)).unwrap();
        db.upsert(&item("c", "r", "c.txt", false)).unwrap();
        let mut ids = db.files_under("d").unwrap();
        ids.sort();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(db.files_under("c").unwrap(), ["c"]);
    }

    #[test]
    fn kept_and_freed_choices_follow_the_tree() {
        let db = Db::open_in_memory().unwrap();
        db.upsert(&item("d", "r", "Photos", true)).unwrap();
        db.upsert(&item("e", "d", "Old", true)).unwrap();
        db.upsert(&item("a", "d", "a.jpg", false)).unwrap();
        db.upsert(&item("b", "e", "b.jpg", false)).unwrap();
        db.upsert(&item("c", "r", "c.txt", false)).unwrap();
        let ids = |all| {
            let mut v: Vec<_> = db
                .wanted_files(all)
                .unwrap()
                .into_iter()
                .map(|i| i.id)
                .collect();
            v.sort();
            v
        };
        assert!(ids(false).is_empty());
        assert_eq!(ids(true), ["a", "b", "c"]);
        db.set_keep("d", Some(true)).unwrap();
        assert_eq!(ids(false), ["a", "b"]);
        assert_eq!(db.keep_of("b").unwrap(), Some(true));
        db.set_keep("e", Some(false)).unwrap();
        assert_eq!(ids(false), ["a"]);
        assert_eq!(db.keep_of("b").unwrap(), Some(false));
        // a new choice for the folder replaces the ones inside it
        db.set_keep("d", Some(true)).unwrap();
        assert_eq!(ids(false), ["a", "b"]);
        db.set_keep("d", None).unwrap();
        assert_eq!(db.keep_of("a").unwrap(), None);
    }

    #[test]
    fn queued_change_keeps_its_base() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.queued_base("a").unwrap(), None);
        db.queue_upload("a", "v1").unwrap();
        assert_eq!(db.queued_base("a").unwrap().as_deref(), Some("v1"));
        db.upload_done("a").unwrap();
        assert_eq!(db.queued_base("a").unwrap(), None);
    }

    #[test]
    fn names_are_unique_and_valid() {
        let db = Db::open_in_memory().unwrap();
        db.upsert(&item("b", "r", "relatório.pdf", false)).unwrap();
        db.upsert(&item("a", "r", "relatório.pdf", false)).unwrap();
        db.upsert(&item("c", "r", "a/b", false)).unwrap();
        db.upsert(&item("d", "r", "..", true)).unwrap();
        let names: Vec<_> = db
            .children("r")
            .unwrap()
            .into_iter()
            .map(|e| e.local_name)
            .collect();
        assert_eq!(
            names,
            vec!["..", "a/b", "relatório.pdf", "relatório (2).pdf"]
                .into_iter()
                .map(|n| match n {
                    ".." => "\u{FF0E}\u{FF0E}".to_string(),
                    "a/b" => "a\u{FF0F}b".to_string(),
                    n => n.to_string(),
                })
                .collect::<Vec<_>>()
        );
        // stable: the lower id keeps the plain name
        assert_eq!(db.resolve("r", "relatório.pdf").unwrap().unwrap().id, "a");
        assert_eq!(
            db.resolve("r", "relatório (2).pdf").unwrap().unwrap().id,
            "b"
        );
    }

    #[test]
    fn resolve_and_remove_subtree() {
        let db = Db::open_in_memory().unwrap();
        db.upsert(&item("docs", "r", "Documentos", true)).unwrap();
        db.upsert(&item("y", "docs", "2026", true)).unwrap();
        db.upsert(&item("n", "y", "notas.txt", false)).unwrap();
        assert_eq!(
            db.resolve("r", "/Documentos/2026/notas.txt")
                .unwrap()
                .unwrap()
                .id,
            "n"
        );
        assert!(db.resolve("r", "Documentos/notas.txt").unwrap().is_none());
        assert!(
            db.resolve("r", "Documentos/2026/notas.txt/x")
                .unwrap()
                .is_none()
        );
        assert_eq!(db.totals("r").unwrap(), (2, 1, 10));
        db.remove("docs").unwrap();
        assert_eq!(db.count().unwrap(), 0);
    }

    #[test]
    fn trashed_upsert_removes_and_state_survives_updates() {
        let db = Db::open_in_memory().unwrap();
        let mut f = item("f", "r", "a.txt", false);
        db.upsert(&f).unwrap();
        db.conn
            .execute("UPDATE items SET state = 'pinned' WHERE id = 'f'", [])
            .unwrap();
        f.name = "b.txt".into();
        db.upsert(&f).unwrap();
        let e = db.resolve("r", "b.txt").unwrap().unwrap();
        assert_eq!(e.state, "pinned");
        f.trashed = true;
        db.upsert(&f).unwrap();
        assert!(db.get("f").unwrap().is_none());
    }
}
