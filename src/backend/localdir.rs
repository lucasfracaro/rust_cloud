//! A local folder that pretends to be a cloud. Used by the tests and to try
//! the mount without an internet account (`rust_cloud account add localdir`).

use super::{AccountInfo, Backend, Change, RemoteItem};
use anyhow::{Context, Result};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const ROOT: &str = ".";

pub struct LocalDir {
    root: PathBuf,
}

impl LocalDir {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, id: &str) -> PathBuf {
        if id == ROOT {
            self.root.clone()
        } else {
            self.root.join(id)
        }
    }

    fn walk(&self, dir: &Path, rel: &str, out: &mut Vec<RemoteItem>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let meta = e.metadata()?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            out.push(RemoteItem {
                id: id.clone(),
                name,
                parent: Some(if rel.is_empty() {
                    ROOT.to_string()
                } else {
                    rel.to_string()
                }),
                is_dir: meta.is_dir(),
                size: (!meta.is_dir()).then_some(meta.len()),
                mtime: mtime.map(|s| format!("@{s}")),
                md5: mtime.map(|s| format!("{s}:{}", meta.len())),
                mime: if meta.is_dir() {
                    "inode/directory".into()
                } else {
                    "application/octet-stream".into()
                },
                trashed: false,
            });
            if meta.is_dir() {
                self.walk(&e.path(), &id, out)?;
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<Vec<RemoteItem>> {
        let mut out = Vec::new();
        self.walk(&self.root, "", &mut out)
            .with_context(|| format!("reading {}", self.root.display()))?;
        Ok(out)
    }
}

impl Backend for LocalDir {
    fn kind(&self) -> &'static str {
        "localdir"
    }

    fn account(&self) -> Result<AccountInfo> {
        Ok(AccountInfo {
            email: self.root.display().to_string(),
            ..Default::default()
        })
    }

    fn root_id(&self) -> Result<String> {
        Ok(ROOT.into())
    }

    fn start_cursor(&self) -> Result<String> {
        Ok("0".into())
    }

    fn list_all(&self, sink: &mut dyn FnMut(Vec<RemoteItem>) -> Result<()>) -> Result<()> {
        sink(self.snapshot()?)
    }

    /// No change feed: reports every item again (upserts are idempotent).
    /// Deletions are not detected; a fresh listing picks them up.
    fn changes(&self, cursor: &str) -> Result<(Vec<Change>, String)> {
        let next = (cursor.parse::<u64>().unwrap_or(0) + 1).to_string();
        Ok((
            self.snapshot()?.into_iter().map(Change::Upsert).collect(),
            next,
        ))
    }

    fn download(&self, id: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        let mut f = std::fs::File::open(self.path(id))?;
        f.seek(SeekFrom::Start(offset))?;
        let mut buf = Vec::with_capacity(len as usize);
        f.take(len).read_to_end(&mut buf)?;
        Ok(buf)
    }

    fn web_link(&self, item: &RemoteItem) -> String {
        format!("file://{}", self.path(&item.id).display())
    }
}
