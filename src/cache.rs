//! Local copies of cloud files, downloaded in chunks as programs read them.
//! Each file is a sparse `<key>.data` plus a `<key>.map` that records which
//! chunks are present and which remote version they belong to.

use crate::backend::{Backend, RemoteItem};
use anyhow::{Result, bail};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub const CHUNK: u64 = 4 << 20;
pub const DEFAULT_LIMIT: u64 = 10 << 30;

#[derive(Debug, Clone)]
struct FileState {
    version: String,
    size: u64,
    have: Vec<bool>,
}

impl FileState {
    fn complete(&self) -> bool {
        self.have.iter().all(|h| *h)
    }
}

type Slot = Arc<Mutex<Option<FileState>>>;

pub struct Cache {
    dir: PathBuf,
    limit: u64,
    files: Mutex<HashMap<String, Slot>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    /// Nothing on disk.
    Online,
    /// Some chunks on disk.
    Partial,
    /// The whole file is on disk.
    Cached,
    /// A download for it is running right now.
    Busy,
}

impl Local {
    pub fn as_str(self) -> &'static str {
        match self {
            Local::Online => "online",
            Local::Partial => "partial",
            Local::Cached => "cached",
            Local::Busy => "downloading",
        }
    }
}

/// What identifies the remote content: a changed version drops the old chunks.
pub fn version_of(item: &RemoteItem) -> String {
    match &item.md5 {
        Some(m) => m.clone(),
        None => format!(
            "{}:{}",
            item.mtime.as_deref().unwrap_or(""),
            item.size.unwrap_or(0)
        ),
    }
}

fn chunks(size: u64) -> usize {
    size.div_ceil(CHUNK) as usize
}

impl Cache {
    pub fn new(dir: PathBuf, limit: u64) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            limit,
            files: Mutex::new(HashMap::new()),
        })
    }

    fn key(id: &str) -> String {
        let h = Sha256::digest(id.as_bytes());
        h.iter().take(16).map(|b| format!("{b:02x}")).collect()
    }

    fn data_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.data", Self::key(id)))
    }

    fn map_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.map", Self::key(id)))
    }

    fn slot(&self, id: &str) -> Slot {
        let mut files = self.files.lock().unwrap();
        files
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(self.load(id))))
            .clone()
    }

    /// `.map`: version, size, chunk flags ("0101…"), id.
    fn load(&self, id: &str) -> Option<FileState> {
        let text = std::fs::read_to_string(self.map_path(id)).ok()?;
        let mut lines = text.lines();
        let version = lines.next()?.to_string();
        let size = lines.next()?.parse().ok()?;
        let have: Vec<bool> = lines
            .next()
            .unwrap_or("")
            .bytes()
            .map(|b| b == b'1')
            .collect();
        if have.len() != chunks(size) || !self.data_path(id).exists() {
            return None;
        }
        Some(FileState {
            version,
            size,
            have,
        })
    }

    fn save(&self, id: &str, st: &FileState) -> Result<()> {
        let flags: String = st.have.iter().map(|h| if *h { '1' } else { '0' }).collect();
        let tmp = self.map_path(id).with_extension("map.tmp");
        std::fs::write(
            &tmp,
            format!("{}\n{}\n{}\n{}\n", st.version, st.size, flags, id),
        )?;
        std::fs::rename(tmp, self.map_path(id))?;
        Ok(())
    }

    /// Makes `st` describe the current remote version, dropping old chunks.
    fn fresh<'a>(
        &self,
        item: &RemoteItem,
        st: &'a mut Option<FileState>,
    ) -> Result<&'a mut FileState> {
        let version = version_of(item);
        let size = item.size.unwrap_or(0);
        if st
            .as_ref()
            .is_none_or(|s| s.version != version || s.size != size)
        {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(self.data_path(&item.id))?;
            f.set_len(size)?;
            let new = FileState {
                version,
                size,
                have: vec![false; chunks(size)],
            };
            self.save(&item.id, &new)?;
            *st = Some(new);
        }
        Ok(st.as_mut().unwrap())
    }

    fn range(item: &RemoteItem, offset: u64, size: u32) -> Option<(u64, u64)> {
        let total = item.size.unwrap_or(0);
        if offset >= total || size == 0 {
            return None;
        }
        Some((offset, (offset + size as u64).min(total)))
    }

    fn read_local(&self, id: &str, start: u64, end: u64) -> Result<Vec<u8>> {
        let f = std::fs::File::open(self.data_path(id))?;
        let mut buf = vec![0u8; (end - start) as usize];
        f.read_exact_at(&mut buf, start)?;
        Ok(buf)
    }

    /// Bytes already on disk, without touching the network; `None` if some are
    /// missing (or another thread is downloading this file).
    pub fn read_cached(&self, item: &RemoteItem, offset: u64, size: u32) -> Option<Vec<u8>> {
        let Some((start, end)) = Self::range(item, offset, size) else {
            return Some(Vec::new());
        };
        let slot = self.slot(&item.id);
        let st = slot.try_lock().ok()?;
        let st = st.as_ref()?;
        if st.version != version_of(item) || st.size != item.size.unwrap_or(0) {
            return None;
        }
        let (first, last) = ((start / CHUNK) as usize, ((end - 1) / CHUNK) as usize);
        if !st.have[first..=last].iter().all(|h| *h) {
            return None;
        }
        self.read_local(&item.id, start, end).ok()
    }

    /// Reads a range, downloading the missing chunks first.
    pub fn read(
        &self,
        item: &RemoteItem,
        offset: u64,
        size: u32,
        backend: &dyn Backend,
    ) -> Result<Vec<u8>> {
        let Some((start, end)) = Self::range(item, offset, size) else {
            return Ok(Vec::new());
        };
        let slot = self.slot(&item.id);
        let completed = {
            let mut guard = slot.lock().unwrap();
            let st = self.fresh(item, &mut guard)?;
            let (first, last) = ((start / CHUNK) as usize, ((end - 1) / CHUNK) as usize);
            let data = std::fs::OpenOptions::new()
                .write(true)
                .open(self.data_path(&item.id))?;
            for c in first..=last {
                if st.have[c] {
                    continue;
                }
                let at = c as u64 * CHUNK;
                let want = CHUNK.min(st.size - at);
                let bytes = backend.download(&item.id, at, want)?;
                if bytes.len() as u64 != want {
                    bail!(
                        "{}: got {} bytes instead of {want}; the file changed in the cloud",
                        item.name,
                        bytes.len()
                    );
                }
                data.write_all_at(&bytes, at)?;
                st.have[c] = true;
                self.save(&item.id, st)?;
            }
            st.complete()
        };
        let out = self.read_local(&item.id, start, end)?;
        if completed {
            let _ = self.evict(&item.id);
        }
        Ok(out)
    }

    pub fn state(&self, item: &RemoteItem) -> Local {
        let slot = self.slot(&item.id);
        let Ok(st) = slot.try_lock() else {
            return Local::Busy;
        };
        match st.as_ref() {
            Some(s) if s.version == version_of(item) && s.size == item.size.unwrap_or(0) => {
                if s.complete() {
                    Local::Cached
                } else if s.have.iter().any(|h| *h) {
                    Local::Partial
                } else {
                    Local::Online
                }
            }
            _ => Local::Online,
        }
    }

    /// Deletes the local copy of a file ("free up space", stage E3).
    #[allow(dead_code)]
    pub fn free(&self, id: &str) -> Result<()> {
        let slot = self.slot(id);
        let mut st = slot.lock().unwrap();
        let _ = std::fs::remove_file(self.data_path(id));
        let _ = std::fs::remove_file(self.map_path(id));
        *st = None;
        Ok(())
    }

    /// Bytes the cache really uses on disk (sparse files count what is filled).
    pub fn used(&self) -> u64 {
        std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok()?.metadata().ok())
                    .map(|m| m.blocks() * 512)
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Removes the least recently used copies until the cache fits its limit.
    /// `keep` (the file just read) and files in use are left alone.
    pub fn evict(&self, keep: &str) -> Result<()> {
        let mut used = self.used();
        if used <= self.limit {
            return Ok(());
        }
        let mut maps: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(&self.dir)?
            .filter_map(|e| {
                let e = e.ok()?;
                let p = e.path();
                if p.extension()? != "map" {
                    return None;
                }
                let id = std::fs::read_to_string(&p)
                    .ok()?
                    .lines()
                    .nth(3)?
                    .to_string();
                let data = p.with_extension("data");
                let t = std::fs::metadata(&data)
                    .and_then(|m| m.accessed().or(m.modified()))
                    .ok()?;
                Some((t, id))
            })
            .collect();
        maps.sort();
        for (_, id) in maps {
            if used <= self.limit {
                break;
            }
            if id == keep {
                continue;
            }
            let slot = self.slot(&id);
            let Ok(mut st) = slot.try_lock() else {
                continue;
            };
            let bytes = std::fs::metadata(self.data_path(&id))
                .map(|m| m.blocks() * 512)
                .unwrap_or(0);
            let _ = std::fs::remove_file(self.data_path(&id));
            let _ = std::fs::remove_file(self.map_path(&id));
            *st = None;
            used = used.saturating_sub(bytes);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::localdir::LocalDir;

    fn setup(name: &str, size: usize) -> (PathBuf, LocalDir, RemoteItem, Vec<u8>) {
        let base = std::env::temp_dir().join(format!("rc-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let remote = base.join("remote");
        std::fs::create_dir_all(&remote).unwrap();
        let content: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        std::fs::write(remote.join("big.bin"), &content).unwrap();
        let b = LocalDir::new(&remote);
        let mut items = Vec::new();
        b.list_all(&mut |v| {
            items.extend(v);
            Ok(())
        })
        .unwrap();
        (base, b, items.remove(0), content)
    }

    #[test]
    fn reads_download_only_needed_chunks() {
        let size = (CHUNK * 2 + 1000) as usize;
        let (base, b, item, content) = setup("chunks", size);
        let cache = Cache::new(base.join("cache"), DEFAULT_LIMIT).unwrap();
        assert_eq!(cache.state(&item), Local::Online);
        assert!(cache.read_cached(&item, 0, 10).is_none());

        let off = CHUNK + 5;
        let got = cache.read(&item, off, 100, &b).unwrap();
        assert_eq!(got, &content[off as usize..off as usize + 100]);
        assert_eq!(cache.state(&item), Local::Partial);
        assert!(cache.read_cached(&item, off, 100).is_some());
        assert!(cache.read_cached(&item, 0, 10).is_none());

        // across the last two chunks, clipped at the end of the file
        let tail = cache.read(&item, CHUNK * 2 - 10, 5000, &b).unwrap();
        assert_eq!(tail, &content[(CHUNK * 2 - 10) as usize..]);
        cache.read(&item, 0, 1, &b).unwrap();
        assert_eq!(cache.state(&item), Local::Cached);

        // survives a restart
        let again = Cache::new(base.join("cache"), DEFAULT_LIMIT).unwrap();
        assert_eq!(again.state(&item), Local::Cached);
        assert_eq!(again.read_cached(&item, 0, 50).unwrap(), &content[..50]);

        // a new remote version drops the old chunks
        let mut changed = item.clone();
        changed.md5 = Some("other".into());
        assert_eq!(again.state(&changed), Local::Online);

        again.free(&item.id).unwrap();
        assert_eq!(again.state(&item), Local::Online);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn eviction_keeps_the_limit() {
        let (base, b, item, _) = setup("evict", 3 * CHUNK as usize);
        let cache = Cache::new(base.join("cache"), CHUNK * 4).unwrap();
        cache.read(&item, 0, (3 * CHUNK) as u32, &b).unwrap();
        assert_eq!(cache.state(&item), Local::Cached);
        let small = Cache::new(base.join("cache"), CHUNK).unwrap();
        small.evict("nothing").unwrap();
        assert_eq!(small.state(&item), Local::Online);
        let _ = std::fs::remove_dir_all(base);
    }
}
