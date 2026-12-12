//! A local folder that pretends to be a cloud. Used by the tests and to try
//! the mount without an internet account (`rust_cloud account add localdir`).
//! Ids are inode numbers, so they survive renames like cloud ids do; trashed
//! items go to `.rust_cloud-trash` inside the folder.

use super::{AccountInfo, Backend, Change, RemoteItem};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

pub const ROOT: &str = "root";
const TRASH: &str = ".rust_cloud-trash";

pub struct LocalDir {
    root: PathBuf,
    paths: Mutex<HashMap<String, PathBuf>>,
}

fn item_of(id: String, name: String, parent: String, path: &Path) -> Result<RemoteItem> {
    let meta = std::fs::metadata(path)?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    Ok(RemoteItem {
        id,
        name,
        parent: Some(parent),
        is_dir: meta.is_dir(),
        size: (!meta.is_dir()).then_some(meta.len()),
        mtime: mtime.map(|n| format!("@{}", n / 1_000_000_000)),
        md5: mtime.map(|n| format!("{n}:{}", meta.len())),
        mime: if meta.is_dir() {
            "inode/directory".into()
        } else {
            "application/octet-stream".into()
        },
        trashed: false,
    })
}

impl LocalDir {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let mut paths = HashMap::new();
        paths.insert(ROOT.to_string(), root.clone());
        Self {
            root,
            paths: Mutex::new(paths),
        }
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        if let Some(p) = self.paths.lock().unwrap().get(id) {
            return Ok(p.clone());
        }
        self.snapshot()?;
        self.paths
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .with_context(|| format!("no item {id}"))
    }

    fn walk(&self, dir: &Path, parent: &str, out: &mut Vec<RemoteItem>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == TRASH {
                continue;
            }
            let path = e.path();
            let id = std::fs::metadata(&path)?.ino().to_string();
            self.paths.lock().unwrap().insert(id.clone(), path.clone());
            let item = item_of(id.clone(), name, parent.to_string(), &path)?;
            let is_dir = item.is_dir;
            out.push(item);
            if is_dir {
                self.walk(&path, &id, out)?;
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<Vec<RemoteItem>> {
        let mut out = Vec::new();
        self.walk(&self.root, ROOT, &mut out)
            .with_context(|| format!("reading {}", self.root.display()))?;
        Ok(out)
    }

    fn describe(&self, id: &str) -> Result<RemoteItem> {
        let path = self.path(id)?;
        let parent_path = path.parent().context("no parent")?;
        let parent = if parent_path == self.root {
            ROOT.to_string()
        } else {
            std::fs::metadata(parent_path)?.ino().to_string()
        };
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        item_of(id.to_string(), name, parent, &path)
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
        let now = self.snapshot()?;
        let seen: std::collections::HashSet<&str> = now.iter().map(|i| i.id.as_str()).collect();
        // Known items no longer in the folder were deleted.
        let gone: Vec<String> = {
            let mut paths = self.paths.lock().unwrap();
            let gone: Vec<String> = paths
                .keys()
                .filter(|id| *id != ROOT && !seen.contains(id.as_str()))
                .cloned()
                .collect();
            for id in &gone {
                paths.remove(id);
            }
            gone
        };
        let mut changes: Vec<Change> = now.into_iter().map(Change::Upsert).collect();
        changes.extend(gone.into_iter().map(Change::Removed));
        Ok((changes, next))
    }

    fn download(&self, id: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        let mut f = std::fs::File::open(self.path(id)?)?;
        f.seek(SeekFrom::Start(offset))?;
        let mut buf = Vec::with_capacity(len as usize);
        f.take(len).read_to_end(&mut buf)?;
        Ok(buf)
    }

    fn web_link(&self, item: &RemoteItem) -> String {
        match self.path(&item.id) {
            Ok(p) => format!("file://{}", p.display()),
            Err(_) => String::new(),
        }
    }

    fn create(&self, parent: &str, name: &str, is_dir: bool) -> Result<RemoteItem> {
        let path = self.path(parent)?.join(name);
        if path.exists() {
            bail!("{name} already exists");
        }
        if is_dir {
            std::fs::create_dir(&path)?;
        } else {
            std::fs::File::create(&path)?;
        }
        let id = std::fs::metadata(&path)?.ino().to_string();
        self.paths.lock().unwrap().insert(id.clone(), path);
        self.describe(&id)
    }

    fn update(
        &self,
        id: &str,
        name: Option<&str>,
        parents: Option<(&str, &str)>,
    ) -> Result<RemoteItem> {
        let from = self.path(id)?;
        let dir = match parents {
            Some((_, new)) => self.path(new)?,
            None => from.parent().unwrap().to_path_buf(),
        };
        let file_name = name
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(from.file_name().unwrap()));
        let to = dir.join(file_name);
        std::fs::rename(&from, &to)?;
        // ids of everything under a moved folder keep pointing at old paths
        self.paths.lock().unwrap().insert(id.to_string(), to);
        if std::fs::metadata(self.path(id)?)?.is_dir() {
            self.snapshot()?;
        }
        self.describe(id)
    }

    fn trash(&self, id: &str) -> Result<()> {
        let from = self.path(id)?;
        let bin = self.root.join(TRASH);
        std::fs::create_dir_all(&bin)?;
        std::fs::rename(
            &from,
            bin.join(format!(
                "{id}-{}",
                from.file_name().unwrap().to_string_lossy()
            )),
        )?;
        self.paths.lock().unwrap().remove(id);
        Ok(())
    }

    fn upload(&self, id: &str, src: &Path) -> Result<RemoteItem> {
        let to = self.path(id)?;
        std::fs::copy(src, &to)?;
        self.describe(id)
    }

    fn get(&self, id: &str) -> Result<Option<RemoteItem>> {
        match self.path(id) {
            Ok(p) if p.exists() => Ok(Some(self.describe(id)?)),
            _ => Ok(None),
        }
    }
}
