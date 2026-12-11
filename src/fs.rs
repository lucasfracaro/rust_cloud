//! The account folder, served with FUSE. Names and attributes come from the
//! local database, so listing a folder never waits for the network; only
//! reading a file's content may, and that runs on its own thread.

use crate::backend::{Backend, RemoteItem, is_online_document};
use crate::cache::{Cache, Local};
use crate::db::{Db, Entry};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, LockOwner,
    OpenFlags, ReplyAttr, ReplyData, ReplyDirectory, ReplyEntry, ReplyOpen, ReplyStatfs,
    ReplyXattr, Request,
};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TTL: Duration = Duration::from_secs(1);
pub const XATTR_STATE: &str = "user.cloud.state";
pub const XATTR_ID: &str = "user.cloud.id";

#[derive(Default)]
struct Inodes {
    by_ino: HashMap<u64, String>,
    by_id: HashMap<String, u64>,
    next: u64,
}

impl Inodes {
    fn ino(&mut self, id: &str) -> u64 {
        if let Some(i) = self.by_id.get(id) {
            return *i;
        }
        self.next += 1;
        let i = self.next;
        self.by_ino.insert(i, id.to_string());
        self.by_id.insert(id.to_string(), i);
        i
    }
}

/// A folder's children and the database generation they were read at.
type Listing = (u64, Arc<Vec<Entry>>);

pub struct CloudFs {
    root_id: String,
    db: Mutex<Db>,
    backend: Arc<dyn Backend>,
    cache: Arc<Cache>,
    inodes: Mutex<Inodes>,
    /// Folder listings, valid while `generation` does not change.
    listings: Mutex<HashMap<String, Listing>>,
    /// Bumped by the sync thread after it changes the database.
    generation: Arc<AtomicU64>,
    uid: u32,
    gid: u32,
    /// (limit, used) in bytes, if the cloud reports a quota.
    quota: Option<(u64, u64)>,
    /// Shown as the root folder's date.
    mounted_at: u64,
}

/// RFC 3339 (`2026-12-01T10:00:00.000Z`) or `@<unix seconds>`.
pub fn parse_time(s: &str) -> Option<SystemTime> {
    if let Some(secs) = s.strip_prefix('@') {
        return Some(UNIX_EPOCH + Duration::from_secs(secs.parse().ok()?));
    }
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hh * 3600 + mm * 60 + ss;
    (secs >= 0).then(|| UNIX_EPOCH + Duration::from_secs(secs as u64))
}

fn desktop_icon(mime: &str) -> &'static str {
    match mime.rsplit('.').next().unwrap_or("") {
        "spreadsheet" => "x-office-spreadsheet",
        "presentation" => "x-office-presentation",
        "drawing" => "x-office-drawing",
        "form" => "text-html",
        _ => "x-office-document",
    }
}

/// The `.desktop` link that stands for an online-only document.
pub fn desktop_link(item: &RemoteItem, url: &str) -> Vec<u8> {
    let name = item.name.replace(['\n', '\r'], " ");
    format!(
        "[Desktop Entry]\nType=Link\nName={name}\nIcon={}\nURL={url}\n",
        desktop_icon(&item.mime)
    )
    .into_bytes()
}

impl CloudFs {
    pub fn new(
        root_id: String,
        db: Db,
        backend: Arc<dyn Backend>,
        cache: Arc<Cache>,
        generation: Arc<AtomicU64>,
        quota: Option<(u64, u64)>,
    ) -> Self {
        let mut inodes = Inodes {
            next: 1,
            ..Default::default()
        };
        inodes.by_ino.insert(1, root_id.clone());
        inodes.by_id.insert(root_id.clone(), 1);
        Self {
            root_id,
            db: Mutex::new(db),
            backend,
            cache,
            inodes: Mutex::new(inodes),
            listings: Mutex::new(HashMap::new()),
            generation,
            uid: unsafe { libc_getuid() },
            gid: unsafe { libc_getgid() },
            quota,
            mounted_at: crate::auth::now(),
        }
    }

    fn id_of(&self, ino: INodeNo) -> Option<String> {
        self.inodes.lock().unwrap().by_ino.get(&ino.0).cloned()
    }

    fn ino_of(&self, id: &str) -> INodeNo {
        INodeNo(self.inodes.lock().unwrap().ino(id))
    }

    fn children(&self, dir: &str) -> Option<Arc<Vec<Entry>>> {
        let generation = self.generation.load(Ordering::Acquire);
        if let Some((g, list)) = self.listings.lock().unwrap().get(dir)
            && *g == generation
        {
            return Some(list.clone());
        }
        let list = Arc::new(self.db.lock().unwrap().children(dir).ok()?);
        self.listings
            .lock()
            .unwrap()
            .insert(dir.to_string(), (generation, list.clone()));
        Some(list)
    }

    fn item(&self, id: &str) -> Option<RemoteItem> {
        if id == self.root_id {
            return Some(RemoteItem {
                id: id.to_string(),
                name: String::new(),
                parent: None,
                is_dir: true,
                size: None,
                mtime: Some(format!("@{}", self.mounted_at)),
                md5: None,
                mime: String::new(),
                trashed: false,
            });
        }
        self.db.lock().unwrap().get(id).ok().flatten()
    }

    fn link_bytes(&self, item: &RemoteItem) -> Vec<u8> {
        desktop_link(item, &self.backend.web_link(item))
    }

    fn attr(&self, ino: INodeNo, item: &RemoteItem) -> FileAttr {
        let time = item
            .mtime
            .as_deref()
            .and_then(parse_time)
            .unwrap_or(UNIX_EPOCH);
        let (kind, perm, size) = if item.is_dir {
            (FileType::Directory, 0o555, 0)
        } else if is_online_document(&item.mime, item.is_dir) {
            (
                FileType::RegularFile,
                0o444,
                self.link_bytes(item).len() as u64,
            )
        } else {
            (FileType::RegularFile, 0o444, item.size.unwrap_or(0))
        };
        let blocks = if item.is_dir {
            0
        } else {
            match self.cache.state(item) {
                Local::Cached => size.div_ceil(512),
                _ => 0,
            }
        };
        FileAttr {
            ino,
            size,
            blocks,
            atime: time,
            mtime: time,
            ctime: time,
            crtime: time,
            kind,
            perm,
            nlink: if item.is_dir { 2 } else { 1 },
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn state_of(&self, item: &RemoteItem) -> &'static str {
        if item.is_dir {
            "folder"
        } else if is_online_document(&item.mime, false) {
            "document"
        } else {
            self.cache.state(item).as_str()
        }
    }
}

unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
    #[link_name = "getgid"]
    fn libc_getgid() -> u32;
}

fn reply_xattr(reply: ReplyXattr, value: &[u8], size: u32) {
    if size == 0 {
        reply.size(value.len() as u32);
    } else if value.len() as u32 <= size {
        reply.data(value);
    } else {
        reply.error(Errno::ERANGE);
    }
}

impl Filesystem for CloudFs {
    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let Some(dir) = self.id_of(parent) else {
            return reply.error(Errno::ENOENT);
        };
        let Some(list) = self.children(&dir) else {
            return reply.error(Errno::EIO);
        };
        let name = name.to_string_lossy();
        let Some(e) = list.iter().find(|e| e.local_name == name) else {
            return reply.error(Errno::ENOENT);
        };
        match self.item(&e.id) {
            Some(item) => {
                let ino = self.ino_of(&e.id);
                reply.entry(&TTL, &self.attr(ino, &item), Generation(0));
            }
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        match self.id_of(ino).and_then(|id| self.item(&id)) {
            Some(item) => reply.attr(&TTL, &self.attr(ino, &item)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let Some(dir) = self.id_of(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let Some(list) = self.children(&dir) else {
            return reply.error(Errno::EIO);
        };
        let parent_ino = self
            .item(&dir)
            .and_then(|i| i.parent)
            .map(|p| self.ino_of(&p))
            .unwrap_or(INodeNo::ROOT);
        let mut all: Vec<(INodeNo, FileType, &str)> = vec![
            (ino, FileType::Directory, "."),
            (parent_ino, FileType::Directory, ".."),
        ];
        for e in list.iter() {
            let kind = if e.is_dir {
                FileType::Directory
            } else {
                FileType::RegularFile
            };
            all.push((self.ino_of(&e.id), kind, e.local_name.as_str()));
        }
        for (i, (ino, kind, name)) in all.into_iter().enumerate().skip(offset as usize) {
            if reply.add(ino, (i + 1) as u64, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn open(
        &self,
        _req: &Request,
        ino: INodeNo,
        flags: OpenFlags,
        _kill_suid_gid: bool,
        reply: ReplyOpen,
    ) {
        if flags.0 & 0o3 != 0 {
            return reply.error(Errno::EROFS);
        }
        match self.id_of(ino).and_then(|id| self.item(&id)) {
            Some(item) if item.is_dir => reply.error(Errno::EISDIR),
            Some(_) => reply.opened(FileHandle(0), FopenFlags::empty()),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let Some(item) = self.id_of(ino).and_then(|id| self.item(&id)) else {
            return reply.error(Errno::ENOENT);
        };
        if is_online_document(&item.mime, item.is_dir) {
            let bytes = self.link_bytes(&item);
            let start = (offset as usize).min(bytes.len());
            let end = (start + size as usize).min(bytes.len());
            return reply.data(&bytes[start..end]);
        }
        if let Some(data) = self.cache.read_cached(&item, offset, size) {
            return reply.data(&data);
        }
        let cache = self.cache.clone();
        let backend = self.backend.clone();
        std::thread::spawn(
            move || match cache.read(&item, offset, size, backend.as_ref()) {
                Ok(data) => reply.data(&data),
                Err(e) => {
                    eprintln!("read {}: {e:#}", item.name);
                    reply.error(Errno::EIO);
                }
            },
        );
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        const B: u64 = 4096;
        let (blocks, free) = match self.quota {
            Some((limit, used)) if limit > 0 => (limit / B, limit.saturating_sub(used) / B),
            _ => (1 << 40, 1 << 40),
        };
        reply.statfs(
            blocks,
            free,
            free,
            1 << 30,
            1 << 30,
            B as u32,
            255,
            B as u32,
        );
    }

    fn getxattr(&self, _req: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
        let Some(item) = self.id_of(ino).and_then(|id| self.item(&id)) else {
            return reply.error(Errno::ENOENT);
        };
        let value = match name.to_str() {
            Some(XATTR_STATE) => self.state_of(&item).to_string(),
            Some(XATTR_ID) => item.id.clone(),
            _ => return reply.error(Errno::ENODATA),
        };
        reply_xattr(reply, value.as_bytes(), size);
    }

    fn listxattr(&self, _req: &Request, _ino: INodeNo, size: u32, reply: ReplyXattr) {
        let names = format!("{XATTR_STATE}\0{XATTR_ID}\0");
        reply_xattr(reply, names.as_bytes(), size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        let t = parse_time("2026-12-01T10:00:00.000Z").unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_796_119_200
        );
        assert_eq!(
            parse_time("1970-01-01T00:00:01Z").unwrap(),
            UNIX_EPOCH + Duration::from_secs(1)
        );
        assert_eq!(
            parse_time("@5").unwrap(),
            UNIX_EPOCH + Duration::from_secs(5)
        );
        assert!(parse_time("ontem").is_none());
    }

    #[test]
    fn link_file() {
        let item = RemoteItem {
            id: "abc".into(),
            name: "Orçamento".into(),
            parent: None,
            is_dir: false,
            size: None,
            mtime: None,
            md5: None,
            mime: "application/vnd.google-apps.spreadsheet".into(),
            trashed: false,
        };
        let text = String::from_utf8(desktop_link(&item, "https://x/abc")).unwrap();
        assert!(
            text.contains(
                "Type=Link\nName=Orçamento\nIcon=x-office-spreadsheet\nURL=https://x/abc"
            )
        );
    }
}
