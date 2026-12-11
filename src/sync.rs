//! Brings the local database up to date with the cloud: a full listing the
//! first time, then only the changes.

use crate::backend::Backend;
use crate::db::Db;
use anyhow::Result;

pub const CURSOR: &str = "cursor";
pub const ROOT: &str = "root_id";
pub const LAST_SYNC: &str = "last_sync";

#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub full: bool,
    pub items: u64,
}

pub fn sync(db: &Db, backend: &dyn Backend) -> Result<Report> {
    let report = match db.meta(CURSOR)? {
        Some(cursor) => {
            let (changes, next) = backend.changes(&cursor)?;
            db.begin()?;
            let result = (|| {
                for c in &changes {
                    db.apply(c)?;
                }
                db.set_meta(CURSOR, &next)
            })();
            finish(db, result)?;
            Report {
                full: false,
                items: changes.len() as u64,
            }
        }
        None => full(db, backend)?,
    };
    db.set_meta(LAST_SYNC, &crate::auth::now().to_string())?;
    Ok(report)
}

/// Full listing. The cursor is taken before listing, so nothing that changes
/// during the listing is lost: it comes again in the next `changes`.
fn full(db: &Db, backend: &dyn Backend) -> Result<Report> {
    let cursor = backend.start_cursor()?;
    let root = backend.root_id()?;
    let mut items = 0u64;
    db.begin()?;
    let result = (|| {
        db.clear_items()?;
        backend.list_all(&mut |batch| {
            items += batch.len() as u64;
            for it in &batch {
                db.upsert(it)?;
            }
            Ok(())
        })?;
        db.set_meta(ROOT, &root)?;
        db.set_meta(CURSOR, &cursor)
    })();
    finish(db, result)?;
    Ok(Report { full: true, items })
}

fn finish(db: &Db, result: Result<()>) -> Result<()> {
    match result {
        Ok(()) => db.commit(),
        Err(e) => {
            db.rollback();
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{AccountInfo, Change, RemoteItem};
    use crate::db::tests::item;
    use anyhow::bail;

    struct Fake {
        files: Vec<RemoteItem>,
        pending: std::sync::Mutex<Vec<Change>>,
        fail_listing: bool,
    }

    impl Backend for Fake {
        fn kind(&self) -> &'static str {
            "fake"
        }
        fn account(&self) -> Result<AccountInfo> {
            Ok(AccountInfo::default())
        }
        fn root_id(&self) -> Result<String> {
            Ok("r".into())
        }
        fn start_cursor(&self) -> Result<String> {
            Ok("1".into())
        }
        fn list_all(&self, sink: &mut dyn FnMut(Vec<RemoteItem>) -> Result<()>) -> Result<()> {
            for chunk in self.files.chunks(2) {
                sink(chunk.to_vec())?;
            }
            if self.fail_listing {
                bail!("network down");
            }
            Ok(())
        }
        fn changes(&self, cursor: &str) -> Result<(Vec<Change>, String)> {
            let next = (cursor.parse::<u32>().unwrap() + 1).to_string();
            Ok((std::mem::take(&mut *self.pending.lock().unwrap()), next))
        }
        fn download(&self, _: &str, _: u64, _: u64) -> Result<Vec<u8>> {
            bail!("not used")
        }
        fn web_link(&self, _: &RemoteItem) -> String {
            String::new()
        }
        fn create(&self, _: &str, _: &str, _: bool) -> Result<RemoteItem> {
            bail!("not used")
        }
        fn update(&self, _: &str, _: Option<&str>, _: Option<(&str, &str)>) -> Result<RemoteItem> {
            bail!("not used")
        }
        fn trash(&self, _: &str) -> Result<()> {
            bail!("not used")
        }
        fn upload(&self, _: &str, _: &std::path::Path) -> Result<RemoteItem> {
            bail!("not used")
        }
        fn get(&self, _: &str) -> Result<Option<RemoteItem>> {
            Ok(None)
        }
    }

    #[test]
    fn full_then_incremental() {
        let db = Db::open_in_memory().unwrap();
        let b = Fake {
            files: vec![
                item("d", "r", "Docs", true),
                item("a", "d", "a.txt", false),
                item("b", "r", "b.txt", false),
            ],
            pending: Default::default(),
            fail_listing: false,
        };
        assert_eq!(
            sync(&db, &b).unwrap(),
            Report {
                full: true,
                items: 3
            }
        );
        assert_eq!(db.meta(ROOT).unwrap().as_deref(), Some("r"));
        assert!(db.resolve("r", "Docs/a.txt").unwrap().is_some());

        let mut moved = item("a", "r", "a.txt", false);
        moved.name = "renomeado.txt".into();
        *b.pending.lock().unwrap() = vec![Change::Upsert(moved), Change::Removed("d".into())];
        assert_eq!(
            sync(&db, &b).unwrap(),
            Report {
                full: false,
                items: 2
            }
        );
        assert!(db.resolve("r", "renomeado.txt").unwrap().is_some());
        assert!(db.resolve("r", "Docs").unwrap().is_none());
        assert_eq!(db.meta(CURSOR).unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn failed_listing_leaves_nothing_half_done() {
        let db = Db::open_in_memory().unwrap();
        let b = Fake {
            files: vec![
                item("x", "r", "x", false),
                item("y", "r", "y", false),
                item("z", "r", "z", false),
            ],
            pending: Default::default(),
            fail_listing: true,
        };
        assert!(sync(&db, &b).is_err());
        assert_eq!(db.count().unwrap(), 0);
        assert!(db.meta(CURSOR).unwrap().is_none());
    }
}
