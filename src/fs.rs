//! The account folder, served with FUSE. Names and attributes come from the
//! local database, so listing a folder never waits for the network. Anything
//! that needs the network (downloads, creating, renaming, deleting) runs on
//! its own thread; changed files are uploaded later by the upload queue.

use crate::backend::{Backend, RemoteItem, is_online_document};
use crate::cache::{Cache, Local, version_of};
use crate::db::{Db, Entry};
use anyhow::{Result, bail};
use fuser::{
    BsdFileFlags, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation,
    INodeNo, LockOwner, OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, ReplyXattr,
    Request, TimeOrNow, WriteFlags,
};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TTL: Duration = Duration::from_secs(1);
pub const XATTR_STATE: &str = "user.cloud.state";
pub const XATTR_ID: &str = "user.cloud.id";
/// Written by the file manager's menu: "1" = keep on this device,
/// "0" = free up space.
pub const XATTR_KEEP: &str = "user.cloud.keep";

/// How an account's folder behaves.
pub struct Options {
    /// Deleting in the folder only removes the copy on this computer.
    pub delete_here_only: bool,
    /// Every file is kept on this computer.
    pub download_all: bool,
    /// Where the folder is mounted (to tell the file manager what changed).
    pub mount: PathBuf,
}
/// File handle of a file opened for writing.
const WRITER: FileHandle = FileHandle(1);
const O_TRUNC: i32 = 0o1000;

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

    /// The inode of `old` now stands for `new` (a local file that got a cloud
    /// id, or a file saved over another one).
    fn remap(&mut self, old: &str, new: &str) {
        if let Some(i) = self.by_id.remove(old) {
            self.by_ino.insert(i, new.to_string());
            self.by_id.insert(new.to_string(), i);
        }
    }
}

/// Mode of a backup (by its key, the PC folder), if it still exists.
fn backup_mode(key: &str) -> Option<crate::backup::Mode> {
    crate::backup::Backups::load()
        .ok()?
        .list
        .into_iter()
        .find(|b| b.key() == key)
        .map(|b| b.mode)
}

/// Temporary and lock files that programs create next to the files they edit.
/// They stay on this computer and never go to the cloud.
pub fn local_only(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (name.starts_with(".~lock.") && name.ends_with('#'))
        || name.starts_with("~$")
        || name.starts_with(".goutputstream-")
        || name == ".directory"
        || name.starts_with(".Trash-")
        || name.ends_with('~')
        || [".tmp", ".swp", ".swx", ".kate-swp", ".part", ".crdownload"]
            .iter()
            .any(|ext| lower.ends_with(ext))
}

/// `report.pdf` → `report (conflict 2026-12-11 18-05).pdf`, in the user's language.
pub fn conflict_name(name: &str) -> String {
    let word = crate::tr("conflict", "conflito");
    let secs = crate::auth::now();
    let (days, rest) = (secs / 86400, secs % 86400);
    // civil from days (Howard Hinnant)
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let stamp = format!(
        "{y}-{m:02}-{d:02} {:02}-{:02}",
        rest / 3600,
        rest % 3600 / 60
    );
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({word} {stamp}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({word} {stamp})"),
    }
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

/// A folder's children and the database generation they were read at.
type Listing = (u64, Arc<Vec<Entry>>);

/// Everything the FUSE threads, the worker threads and the upload queue share.
pub struct Shared {
    root_id: String,
    db: Mutex<Db>,
    backend: Arc<dyn Backend>,
    cache: Arc<Cache>,
    inodes: Mutex<Inodes>,
    /// Folder listings, valid while `generation` does not change.
    listings: Mutex<HashMap<String, Listing>>,
    /// Bumped whenever the database changes (sync, local changes).
    generation: Arc<AtomicU64>,
    /// Files open for writing: id → (open handles, cloud version they started from).
    writers: Mutex<HashMap<String, (u32, String)>>,
    uid: u32,
    gid: u32,
    /// (limit, used) in bytes, if the cloud reports a quota.
    quota: Option<(u64, u64)>,
    /// Shown as the root folder's date.
    mounted_at: u64,
    /// Deleting in the folder only removes the item from this computer.
    delete_here_only: bool,
    download_all: bool,
    mount: PathBuf,
    /// Uploads that failed often enough to have told the user.
    told_failing: Mutex<std::collections::HashSet<String>>,
    /// Last "delete what exists only in the cloud" the user confirmed:
    /// (backup, when). Deleting a folder deletes file by file; one
    /// confirmation covers the rest for a while.
    backup_confirmed: Mutex<Option<(String, std::time::Instant)>>,
}

/// The user said no: the error the program that deleted gets is "not allowed".
#[derive(Debug)]
pub struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("refused by the user")
    }
}

impl std::error::Error for Refused {}

pub struct CloudFs(Arc<Shared>);

unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
    #[link_name = "getgid"]
    fn libc_getgid() -> u32;
}

fn fail(what: &str, e: anyhow::Error) -> Errno {
    eprintln!("{what}: {e:#}");
    if e.downcast_ref::<Refused>().is_some() {
        return Errno::EPERM;
    }
    Errno::EIO
}

impl CloudFs {
    pub fn new(
        root_id: String,
        db: Db,
        backend: Arc<dyn Backend>,
        cache: Arc<Cache>,
        generation: Arc<AtomicU64>,
        quota: Option<(u64, u64)>,
        opts: Options,
    ) -> Self {
        let mut inodes = Inodes {
            next: 1,
            ..Default::default()
        };
        inodes.by_ino.insert(1, root_id.clone());
        inodes.by_id.insert(root_id.clone(), 1);
        Self(Arc::new(Shared {
            root_id,
            db: Mutex::new(db),
            backend,
            cache,
            inodes: Mutex::new(inodes),
            listings: Mutex::new(HashMap::new()),
            generation,
            writers: Mutex::new(HashMap::new()),
            uid: unsafe { libc_getuid() },
            gid: unsafe { libc_getgid() },
            quota,
            mounted_at: crate::auth::now(),
            delete_here_only: opts.delete_here_only,
            download_all: opts.download_all,
            mount: opts.mount,
            told_failing: Mutex::new(Default::default()),
            backup_confirmed: Mutex::new(None),
        }))
    }

    /// Handle for the upload queue.
    pub fn shared(&self) -> Arc<Shared> {
        self.0.clone()
    }

    /// Runs `f` on its own thread (it may wait for the network).
    fn spawn(&self, f: impl FnOnce(Arc<Shared>) + Send + 'static) {
        let s = self.0.clone();
        std::thread::spawn(move || f(s));
    }
}

impl Shared {
    fn changed(&self) {
        self.generation.fetch_add(1, Ordering::Release);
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

    fn child(&self, parent: INodeNo, name: &OsStr) -> Option<Entry> {
        let dir = self.id_of(parent)?;
        let name = name.to_string_lossy();
        self.children(&dir)?
            .iter()
            .find(|e| e.local_name == name)
            .cloned()
    }

    /// The item as this computer sees it: a file with local changes has the
    /// local size.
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
        let mut item = self.db.lock().unwrap().get(id).ok().flatten()?;
        if !item.is_dir
            && let Some(size) = self.cache.local_size(id)
        {
            item.size = Some(size);
            // Changed here: the time of the local change, not the cloud's.
            if let Ok(t) = std::fs::metadata(self.cache.data_path(id)).and_then(|m| m.modified())
                && let Ok(d) = t.duration_since(UNIX_EPOCH)
            {
                item.mtime = Some(format!("@{}", d.as_secs()));
            }
        }
        Some(item)
    }

    /// Items created in a folder that exists only here, or with a name of a
    /// temporary file, stay on this computer.
    fn stays_local(&self, parent: &str, name: &str) -> bool {
        local_only(name) || (parent != self.root_id && self.is_local(parent))
    }

    /// `.Trash-UID/files` at the top of the folder (the file manager's trash).
    fn is_trash_files(&self, id: &str) -> bool {
        let db = self.db.lock().unwrap();
        let Ok(Some(files)) = db.get(id) else {
            return false;
        };
        let Some(parent) = files.parent.as_deref() else {
            return false;
        };
        files.name == "files"
            && matches!(db.get(parent), Ok(Some(t)) if t.name.starts_with(".Trash-")
                && t.parent.as_deref() == Some(self.root_id.as_str()))
    }

    /// The trash keeps no copy of a cloud item, so its `.trashinfo` goes too.
    fn drop_trash_info(&self, trash_files: &str, info_name: &str) {
        let id = {
            let db = self.db.lock().unwrap();
            let Ok(Some(files)) = db.get(trash_files) else {
                return;
            };
            let trash = files.parent.unwrap_or_default();
            let dirs = db.children(&trash).unwrap_or_default();
            let Some(info) = dirs.iter().find(|e| e.local_name == "info") else {
                return;
            };
            let found = db.children(&info.id).unwrap_or_default();
            found
                .into_iter()
                .find(|e| e.local_name == info_name)
                .map(|e| e.id)
        };
        if let Some(id) = id {
            self.forget(&id);
        }
    }

    fn is_local(&self, id: &str) -> bool {
        self.db.lock().unwrap().is_local(id).unwrap_or(false)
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
            (FileType::Directory, 0o755, 0)
        } else if is_online_document(&item.mime, item.is_dir) {
            (
                FileType::RegularFile,
                0o444,
                self.link_bytes(item).len() as u64,
            )
        } else {
            (FileType::RegularFile, 0o644, item.size.unwrap_or(0))
        };
        let blocks = if item.is_dir {
            0
        } else {
            match self.cache.state(item) {
                Local::Cached | Local::Pending => size.div_ceil(512),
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

    fn entry_attr(&self, id: &str) -> Option<(FileAttr, INodeNo)> {
        let item = self.item(id)?;
        let ino = self.ino_of(id);
        Some((self.attr(ino, &item), ino))
    }

    /// What the file manager shows for an item: `online`, `partial`,
    /// `cached`, `kept` (always on this device), `downloading`, `pending`,
    /// `error` (could not be sent yet), `document`, `local`, or for folders
    /// `folder` / `folder-kept`.
    fn state_of(&self, item: &RemoteItem) -> &'static str {
        let kept = || {
            self.db
                .lock()
                .unwrap()
                .keep_of(&item.id)
                .ok()
                .flatten()
                .unwrap_or(self.download_all)
        };
        if item.is_dir {
            return if kept() { "folder-kept" } else { "folder" };
        }
        if is_online_document(&item.mime, false) {
            return "document";
        }
        if self.is_local(&item.id) {
            return "local";
        }
        match self.cache.state(item) {
            Local::Pending
                if self
                    .db
                    .lock()
                    .unwrap()
                    .upload_attempts(&item.id)
                    .unwrap_or(0)
                    >= 2 =>
            {
                "error"
            }
            Local::Cached if kept() => "kept",
            st => st.as_str(),
        }
    }

    /// (changes waiting to be sent, of which failing).
    pub fn upload_summary(&self) -> (u64, u64) {
        let db = self.db.lock().unwrap();
        (
            db.pending_uploads().unwrap_or(0),
            db.failing_uploads().unwrap_or(0),
        )
    }

    /// Where an item is in the mounted folder.
    pub fn path_of(&self, id: &str) -> Option<PathBuf> {
        let mut chain = Vec::new();
        let mut cur = id.to_string();
        while cur != self.root_id {
            let parent = self.db.lock().unwrap().get(&cur).ok()??.parent?;
            chain.push((parent.clone(), cur));
            cur = parent;
            if chain.len() > 256 {
                return None;
            }
        }
        let mut path = self.mount.clone();
        for (parent, child) in chain.iter().rev() {
            let list = self.children(parent)?;
            path.push(&list.iter().find(|e| &e.id == child)?.local_name);
        }
        Some(path)
    }

    /// Tells the file manager to redraw these items.
    fn redraw(&self, ids: &[String]) {
        let paths: Vec<PathBuf> = ids.iter().filter_map(|id| self.path_of(id)).collect();
        crate::notify::files_changed(&paths);
    }

    /// "Keep on this device" (true) or "Free up space" (false) for a file or
    /// a whole folder.
    pub fn set_keep(&self, id: &str, keep: bool) -> Result<()> {
        if keep {
            self.db.lock().unwrap().set_keep(id, Some(true))?;
            // the download thread picks it up
            self.changed();
            Ok(())
        } else {
            self.free_space(id)
        }
    }

    /// Remembers an open-for-writing handle.
    fn writer_opened(&self, id: &str, base: String) {
        let mut w = self.writers.lock().unwrap();
        w.entry(id.to_string()).or_insert((0, base)).0 += 1;
    }

    /// Last writer gone: queue the upload if the file changed.
    fn writer_closed(&self, id: &str) {
        let base = {
            let mut w = self.writers.lock().unwrap();
            let Some(e) = w.get_mut(id) else { return };
            e.0 = e.0.saturating_sub(1);
            if e.0 > 0 {
                return;
            }
            w.remove(id).unwrap().1
        };
        self.queue_if_dirty(id, &base);
    }

    fn queue_if_dirty(&self, id: &str, base: &str) {
        if self.cache.dirty(id) > 0 && !self.is_local(id) {
            let _ = self.db.lock().unwrap().queue_upload(id, base);
        }
    }

    /// A change outside an open handle (truncate by path, save over a file).
    fn changed_closed(&self, id: &str, base: &str) {
        if !self.writers.lock().unwrap().contains_key(id) {
            self.queue_if_dirty(id, base);
        }
    }

    fn base_of(&self, id: &str) -> String {
        if let Some((_, b)) = self.writers.lock().unwrap().get(id) {
            return b.clone();
        }
        self.db
            .lock()
            .unwrap()
            .get(id)
            .ok()
            .flatten()
            .map(|i| version_of(&i))
            .unwrap_or_default()
    }

    /// Removes an item here after it went to the cloud's trash (or was local).
    fn forget(&self, id: &str) {
        let db = self.db.lock().unwrap();
        let _ = db.remove(id);
        let _ = db.upload_done(id);
        drop(db);
        let _ = self.cache.free(id);
        self.changed();
    }

    /// Deleting in the folder: to the cloud's trash; in "delete here only"
    /// mode only the copy on this computer goes and the item stays in the
    /// folder as "online only", because the folder shows what is in the cloud.
    fn delete(&self, id: &str) -> Result<()> {
        let in_backup = self.db.lock().unwrap().backup_of_id(id)?;
        if self.is_local(id) {
            self.forget(id);
        } else if !self.delete_here_only
            && let Some((backup, rel, gone)) = in_backup
            && backup_mode(&backup) == Some(crate::backup::Mode::Here)
        {
            // A PC folder backed up in "delete only here" mode.
            if !gone {
                // Still on the PC: deleting here would only be sent again.
                return self.free_space(id);
            }
            let recent = self
                .backup_confirmed
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(b, t)| *b == backup && t.elapsed().as_secs() < 120);
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            if !recent && !crate::backup::confirm_cloud_only_delete(&name) {
                return Err(Refused.into());
            }
            *self.backup_confirmed.lock().unwrap() =
                Some((backup.clone(), std::time::Instant::now()));
            self.backend.trash(id)?;
            self.db.lock().unwrap().backup_del(&backup, &rel)?;
            self.forget(id);
        } else if self.delete_here_only {
            self.free_space(id)?;
        } else {
            self.backend.trash(id)?;
            self.forget(id);
        }
        Ok(())
    }

    /// Drops the local copies of a file or of every file in a folder. They
    /// stay in the cloud. Changes not sent yet are sent first, so nothing is
    /// lost.
    pub fn free_space(&self, id: &str) -> Result<()> {
        {
            // Kept (by a folder's choice or "download everything"): record
            // the exception, or it would come straight back.
            let db = self.db.lock().unwrap();
            if db.keep_of(id)?.unwrap_or(self.download_all) {
                db.set_keep(id, Some(false))?;
            } else {
                db.set_keep(id, None)?;
            }
        }
        let ids = self.db.lock().unwrap().files_under(id)?;
        for f in &ids {
            if self.writers.lock().unwrap().contains_key(f) {
                bail!("{f} is open");
            }
            if self.cache.dirty(f) > 0 {
                let queued = self.db.lock().unwrap().queued_base(f)?;
                let base = queued.unwrap_or_else(|| self.base_of(f));
                self.upload_one(f, &base)?;
                self.db.lock().unwrap().upload_done(f)?;
            }
            self.cache.free(f)?;
        }
        self.changed();
        self.redraw(&ids);
        Ok(())
    }

    /// Internal deletes (a temporary file saved over another) always go to
    /// the cloud's trash: the user did not delete anything.
    fn discard(&self, id: &str) -> Result<()> {
        if !self.is_local(id) {
            self.backend.trash(id)?;
        }
        self.forget(id);
        Ok(())
    }

    /// Downloads the files that should be on this computer and are not
    /// ("download everything", "keep on this device"), and protects them from
    /// the cache's clean-up. Returns how many were fetched.
    pub fn mirror_pass(&self, stop: &std::sync::atomic::AtomicBool) -> usize {
        let files = {
            let db = self.db.lock().unwrap();
            let backed = db.backup_ids().unwrap_or_default();
            let mut files = db.wanted_files(self.download_all).unwrap_or_default();
            files.retain(|f| !backed.contains(&f.id));
            files
        };
        let before = self
            .cache
            .set_kept(files.iter().map(|f| f.id.clone()).collect());
        let mut n = 0;
        let mut done = Vec::new();
        for item in files {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if is_online_document(&item.mime, false) {
                continue;
            }
            match self.cache.state(&item) {
                // already here: only the icon changes, to "kept"
                Local::Cached if !before.contains(&item.id) => done.push(item.id.clone()),
                Local::Cached => {}
                Local::Pending | Local::Busy => {}
                _ => match self.cache.ensure_full(&item, self.backend.as_ref()) {
                    Ok(()) => {
                        n += 1;
                        done.push(item.id.clone());
                    }
                    Err(e) => eprintln!("download {}: {e:#}", item.name),
                },
            }
            if done.len() >= 50 {
                self.redraw(&std::mem::take(&mut done));
            }
        }
        self.redraw(&done);
        n
    }

    /// One step of the upload queue. Returns false when there is nothing due.
    pub fn upload_next(&self) -> Result<bool> {
        let open: Vec<String> = self.writers.lock().unwrap().keys().cloned().collect();
        let job = self
            .db
            .lock()
            .unwrap()
            .next_upload(crate::auth::now(), &open)?;
        let Some((id, base, attempts)) = job else {
            return Ok(false);
        };
        match self.upload_one(&id, &base) {
            Ok(()) => {
                self.told_failing.lock().unwrap().remove(&id);
                self.redraw(std::slice::from_ref(&id));
            }
            Err(e) => {
                let wait = (5u64 << attempts.min(7)).min(600);
                eprintln!("upload {id}: {e:#} (retry in {wait} s)");
                if attempts + 1 >= 3 && self.told_failing.lock().unwrap().insert(id.clone()) {
                    let name = self.item(&id).map(|i| i.name).unwrap_or_default();
                    crate::notify::notice(
                        &format!(
                            "{} {name}",
                            crate::tr("Could not send", "Não consegui enviar")
                        ),
                        &format!(
                            "{e:#}\n{}",
                            crate::tr(
                                "It stays on this computer and will be tried again.",
                                "Ele continua neste computador e será tentado de novo."
                            )
                        ),
                        "dialog-warning",
                    );
                    self.redraw(std::slice::from_ref(&id));
                }
                self.db
                    .lock()
                    .unwrap()
                    .upload_failed(&id, crate::auth::now() + wait)?;
            }
        }
        self.changed();
        Ok(true)
    }

    fn upload_one(&self, id: &str, base: &str) -> Result<()> {
        let seen = self.cache.dirty(id);
        let local = self.db.lock().unwrap().get(id)?;
        let Some(local) = local.filter(|_| seen > 0) else {
            self.db.lock().unwrap().upload_done(id)?;
            return Ok(());
        };
        let parent = local.parent.clone().unwrap_or_else(|| self.root_id.clone());
        let remote = self.backend.get(id)?;
        let path = self.cache.data_path(id);
        match remote {
            // Changed in the cloud too: keep both. The local version becomes a
            // "(conflict …)" copy, the original shows the cloud's version.
            Some(r) if !base.is_empty() && version_of(&r) != base => {
                let copy = self
                    .backend
                    .create(&parent, &conflict_name(&local.name), false)?;
                let up = self.backend.upload(&copy.id, &path)?;
                self.cache.rename_id(id, &up.id)?;
                self.cache.mark_uploaded(&up.id, seen, &up)?;
                let db = self.db.lock().unwrap();
                db.upsert(&up)?;
                db.upsert(&r)?;
                db.upload_done(id)?;
                drop(db);
                eprintln!(
                    "{}: changed on both sides, kept a conflict copy",
                    local.name
                );
                crate::notify::notice(
                    &format!("{}: {}", crate::tr("Conflict", "Conflito"), local.name),
                    &format!(
                        "{} \"{}\".",
                        crate::tr(
                            "It changed in the cloud and here. Both were kept; yours is",
                            "Ele mudou na nuvem e aqui. As duas versões foram guardadas; a sua é"
                        ),
                        up.name
                    ),
                    "dialog-information",
                );
            }
            // Deleted in the cloud meanwhile: put it back with our content.
            None if !r_trashed_folder(&self.db, &parent) => {
                let new = self.backend.create(&parent, &local.name, false)?;
                let up = self.backend.upload(&new.id, &path)?;
                self.cache.rename_id(id, &up.id)?;
                self.cache.mark_uploaded(&up.id, seen, &up)?;
                self.inodes.lock().unwrap().remap(id, &up.id);
                self.db.lock().unwrap().replace_id(id, &up)?;
                self.db.lock().unwrap().upload_done(&up.id)?;
            }
            None => {
                self.db.lock().unwrap().upload_done(id)?;
            }
            Some(_) => {
                let up = self.backend.upload(id, &path)?;
                let clean = self.cache.mark_uploaded(id, seen, &up)?;
                let db = self.db.lock().unwrap();
                db.upsert(&up)?;
                if clean {
                    db.upload_done(id)?;
                } else {
                    // written again during the upload: send the newer content too
                    db.upload_done(id)?;
                    db.queue_upload(id, &version_of(&up))?;
                }
            }
        }
        Ok(())
    }
}

/// True if the folder that held the file is gone too (then there is nowhere
/// to put it back).
fn r_trashed_folder(db: &Mutex<Db>, parent: &str) -> bool {
    let db = db.lock().unwrap();
    let root = db
        .meta(crate::sync::ROOT)
        .ok()
        .flatten()
        .unwrap_or_default();
    parent != root && db.get(parent).ok().flatten().is_none()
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
        let s = &self.0;
        match s.child(parent, name).and_then(|e| s.entry_attr(&e.id)) {
            Some((attr, _)) => reply.entry(&TTL, &attr, Generation(0)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        let s = &self.0;
        match s.id_of(ino).and_then(|id| s.item(&id)) {
            Some(item) => reply.attr(&TTL, &s.attr(ino, &item)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        _mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<BsdFileFlags>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        let s = &self.0;
        let Some(item) = s.id_of(ino).and_then(|id| s.item(&id)) else {
            return reply.error(Errno::ENOENT);
        };
        // Modes, owners and times have no place in the cloud: accepted and ignored.
        let Some(size) = size else {
            return reply.attr(&TTL, &s.attr(ino, &item));
        };
        if item.is_dir {
            return reply.error(Errno::EISDIR);
        }
        if is_online_document(&item.mime, false) {
            return reply.error(Errno::EACCES);
        }
        self.spawn(move |s| {
            let base = s.base_of(&item.id);
            let result = (|| {
                if size > 0 {
                    s.cache.ensure_full(&item, s.backend.as_ref())?;
                } else if s.cache.dirty(&item.id) == 0 {
                    s.cache.create_empty(&item.id)?;
                }
                s.cache.truncate(&item.id, size)
            })();
            match result {
                Ok(()) => {
                    s.changed_closed(&item.id, &base);
                    let item = s.item(&item.id).unwrap_or(item);
                    reply.attr(&TTL, &s.attr(ino, &item));
                }
                Err(e) => reply.error(fail(&item.name, e)),
            }
        });
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let s = &self.0;
        let Some(dir) = s.id_of(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let Some(list) = s.children(&dir) else {
            return reply.error(Errno::EIO);
        };
        let parent_ino = s
            .item(&dir)
            .and_then(|i| i.parent)
            .map(|p| s.ino_of(&p))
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
            all.push((s.ino_of(&e.id), kind, e.local_name.as_str()));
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
        let s = &self.0;
        let Some(item) = s.id_of(ino).and_then(|id| s.item(&id)) else {
            return reply.error(Errno::ENOENT);
        };
        if item.is_dir {
            return reply.error(Errno::EISDIR);
        }
        let writing = flags.0 & 0o3 != 0;
        if !writing {
            return reply.opened(FileHandle(0), FopenFlags::empty());
        }
        if is_online_document(&item.mime, false) {
            return reply.error(Errno::EACCES);
        }
        let truncate = flags.0 & O_TRUNC != 0;
        s.writer_opened(&item.id, s.base_of(&item.id));
        self.spawn(move |s| {
            let result = if truncate {
                s.cache
                    .create_empty(&item.id)
                    .and_then(|()| s.cache.truncate(&item.id, 0))
            } else {
                s.cache.ensure_full(&item, s.backend.as_ref())
            };
            match result {
                Ok(()) => reply.opened(WRITER, FopenFlags::empty()),
                Err(e) => {
                    s.writer_closed(&item.id);
                    reply.error(fail(&item.name, e));
                }
            }
        });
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
        let s = &self.0;
        let Some(item) = s.id_of(ino).and_then(|id| s.item(&id)) else {
            return reply.error(Errno::ENOENT);
        };
        if is_online_document(&item.mime, item.is_dir) {
            let bytes = s.link_bytes(&item);
            let start = (offset as usize).min(bytes.len());
            let end = (start + size as usize).min(bytes.len());
            return reply.data(&bytes[start..end]);
        }
        if let Some(data) = s.cache.read_cached(&item, offset, size) {
            return reply.data(&data);
        }
        self.spawn(
            move |s| match s.cache.read(&item, offset, size, s.backend.as_ref()) {
                Ok(data) => reply.data(&data),
                Err(e) => reply.error(fail(&item.name, e)),
            },
        );
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let s = &self.0;
        let Some(id) = s.id_of(ino) else {
            return reply.error(Errno::ENOENT);
        };
        match s.cache.write(&id, offset, data) {
            Ok(()) => reply.written(data.len() as u32),
            Err(e) => reply.error(fail(&id, e)),
        }
    }

    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        if fh == WRITER
            && let Some(id) = self.0.id_of(ino)
        {
            self.0.writer_closed(&id);
        }
        reply.ok();
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        _flags: i32,
        _kill_suid_gid: bool,
        _owner: Owner,
        reply: ReplyCreate,
    ) {
        let s = &self.0;
        let Some(parent_id) = s.id_of(parent) else {
            return reply.error(Errno::ENOENT);
        };
        if s.child(parent, name).is_some() {
            return reply.error(Errno::EEXIST);
        }
        let name = name.to_string_lossy().into_owned();
        self.spawn(move |s| {
            let result = (|| {
                let id = if s.stays_local(&parent_id, &name) {
                    s.db.lock()
                        .unwrap()
                        .insert_local(&parent_id, &name, false)?
                } else {
                    let item = s.backend.create(&parent_id, &name, false)?;
                    s.db.lock().unwrap().upsert(&item)?;
                    item.id
                };
                s.cache.create_empty(&id)?;
                let base = s.base_of(&id);
                s.writer_opened(&id, base);
                s.changed();
                s.entry_attr(&id)
                    .ok_or_else(|| anyhow::anyhow!("created item vanished"))
            })();
            match result {
                Ok((attr, _)) => {
                    reply.created(&TTL, &attr, Generation(0), WRITER, FopenFlags::empty())
                }
                Err(e) => reply.error(fail(&name, e)),
            }
        });
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        _owner: Owner,
        reply: ReplyEntry,
    ) {
        let s = &self.0;
        let Some(parent_id) = s.id_of(parent) else {
            return reply.error(Errno::ENOENT);
        };
        if s.child(parent, name).is_some() {
            return reply.error(Errno::EEXIST);
        }
        let name = name.to_string_lossy().into_owned();
        // The file manager's trash (.Trash-UID) lives only on this computer;
        // what goes in it is deleted following the account's delete mode.
        if name == ".Trash" {
            return reply.error(Errno::EPERM);
        }
        self.spawn(move |s| {
            let result = (|| {
                let id = if s.stays_local(&parent_id, &name) {
                    s.db.lock().unwrap().insert_local(&parent_id, &name, true)?
                } else {
                    let item = s.backend.create(&parent_id, &name, true)?;
                    s.db.lock().unwrap().upsert(&item)?;
                    item.id
                };
                let item = s
                    .item(&id)
                    .ok_or_else(|| anyhow::anyhow!("created folder vanished"))?;
                s.changed();
                s.entry_attr(&item.id)
                    .ok_or_else(|| anyhow::anyhow!("created folder vanished"))
            })();
            match result {
                Ok((attr, _)) => reply.entry(&TTL, &attr, Generation(0)),
                Err(e) => reply.error(fail(&name, e)),
            }
        });
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let Some(e) = self.0.child(parent, name) else {
            return reply.error(Errno::ENOENT);
        };
        if e.is_dir {
            return reply.error(Errno::EISDIR);
        }
        self.spawn(move |s| match s.delete(&e.id) {
            Ok(()) => reply.ok(),
            Err(err) => reply.error(fail(&e.local_name, err)),
        });
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let s = &self.0;
        let Some(e) = s.child(parent, name) else {
            return reply.error(Errno::ENOENT);
        };
        if !e.is_dir {
            return reply.error(Errno::ENOTDIR);
        }
        // In "delete here only" mode a cloud folder is never really empty:
        // removing it frees the space of everything inside instead.
        let here_only = s.delete_here_only && !s.is_local(&e.id);
        if !here_only && s.children(&e.id).is_some_and(|c| !c.is_empty()) {
            return reply.error(Errno::ENOTEMPTY);
        }
        self.spawn(move |s| match s.delete(&e.id) {
            Ok(()) => reply.ok(),
            Err(err) => reply.error(fail(&e.local_name, err)),
        });
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        let s = &self.0;
        if flags.contains(RenameFlags::RENAME_EXCHANGE) {
            return reply.error(Errno::EINVAL);
        }
        let (Some(src), Some(old_parent), Some(new_parent)) =
            (s.child(parent, name), s.id_of(parent), s.id_of(newparent))
        else {
            return reply.error(Errno::ENOENT);
        };
        let target = s.child(newparent, newname).filter(|t| t.id != src.id);
        if target.is_some() && flags.contains(RenameFlags::RENAME_NOREPLACE) {
            return reply.error(Errno::EEXIST);
        }
        if let Some(t) = &target {
            if t.is_dir && !src.is_dir {
                return reply.error(Errno::EISDIR);
            }
            if !t.is_dir && src.is_dir {
                return reply.error(Errno::ENOTDIR);
            }
            if t.is_dir && s.children(&t.id).is_some_and(|c| !c.is_empty()) {
                return reply.error(Errno::ENOTEMPTY);
            }
        }
        // A cloud item cannot live in a folder that exists only here, except
        // the file manager's trash: moving there is deleting.
        if new_parent != s.root_id && s.is_local(&new_parent) && !s.is_local(&src.id) {
            if !s.is_trash_files(&new_parent) {
                return reply.error(Errno::EXDEV);
            }
            let (trash_files, info) = (
                new_parent.clone(),
                format!("{}.trashinfo", newname.to_string_lossy()),
            );
            return self.spawn(move |s| match s.delete(&src.id) {
                Ok(()) => {
                    s.drop_trash_info(&trash_files, &info);
                    reply.ok()
                }
                Err(e) => reply.error(fail(&src.local_name, e)),
            });
        }
        let new_name = newname.to_string_lossy().into_owned();
        self.spawn(move |s| {
            let result = rename_on(&s, &src, &old_parent, &new_parent, &new_name, target);
            s.changed();
            match result {
                Ok(()) => reply.ok(),
                Err(e) => reply.error(fail(&src.local_name, e)),
            }
        });
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        const B: u64 = 4096;
        let (blocks, free) = match self.0.quota {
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
        let s = &self.0;
        let Some(item) = s.id_of(ino).and_then(|id| s.item(&id)) else {
            return reply.error(Errno::ENOENT);
        };
        let value = match name.to_str() {
            Some(XATTR_STATE) => s.state_of(&item).to_string(),
            Some(XATTR_ID) => item.id.clone(),
            _ => return reply.error(Errno::ENODATA),
        };
        reply_xattr(reply, value.as_bytes(), size);
    }

    fn setxattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        name: &OsStr,
        value: &[u8],
        _flags: i32,
        _position: u32,
        reply: ReplyEmpty,
    ) {
        if name.to_str() != Some(XATTR_KEEP) {
            return reply.error(Errno::EPERM);
        }
        let keep = match value {
            b"1" => true,
            b"0" => false,
            _ => return reply.error(Errno::EINVAL),
        };
        let s = &self.0;
        let Some(id) = s.id_of(ino) else {
            return reply.error(Errno::ENOENT);
        };
        if s.is_local(&id) || id == s.root_id && !keep && s.download_all {
            return reply.error(Errno::EPERM);
        }
        self.spawn(move |s| match s.set_keep(&id, keep) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(fail(&id, e)),
        });
    }

    fn listxattr(&self, _req: &Request, _ino: INodeNo, size: u32, reply: ReplyXattr) {
        let names = format!("{XATTR_STATE}\0{XATTR_ID}\0");
        reply_xattr(reply, names.as_bytes(), size);
    }
}

/// Rename or move, including saving over an existing file and turning a
/// temporary local file into a real cloud file.
fn rename_on(
    s: &Shared,
    src: &Entry,
    old_parent: &str,
    new_parent: &str,
    new_name: &str,
    target: Option<Entry>,
) -> Result<()> {
    let src_local = s.is_local(&src.id);
    if let Some(t) = target {
        if t.is_dir {
            // empty folder in the way (checked by the caller)
            s.discard(&t.id)?;
        } else {
            // Saving over a file (editors write a temporary file, then rename
            // it over the original): the original keeps its cloud id, history
            // and sharing; it just gets the new content.
            if !src_local && let Some(item) = s.item(&src.id) {
                s.cache.ensure_full(&item, s.backend.as_ref())?;
            }
            let base = s.base_of(&t.id);
            s.cache.copy_content(&src.id, &t.id)?;
            s.discard(&src.id)?;
            s.inodes.lock().unwrap().remap(&src.id, &t.id);
            s.changed_closed(&t.id, &base);
            return Ok(());
        }
    }
    if src_local && !src.is_dir && !s.stays_local(new_parent, new_name) {
        // A temporary file that becomes a real file: create it in the cloud.
        let created = s.backend.create(new_parent, new_name, false)?;
        s.db.lock().unwrap().replace_id(&src.id, &created)?;
        s.cache.rename_id(&src.id, &created.id)?;
        s.inodes.lock().unwrap().remap(&src.id, &created.id);
        let open = {
            let mut w = s.writers.lock().unwrap();
            match w.remove(&src.id) {
                Some((n, _)) => {
                    w.insert(created.id.clone(), (n, version_of(&created)));
                    true
                }
                None => false,
            }
        };
        if !open {
            s.queue_if_dirty(&created.id, &version_of(&created));
        }
        return Ok(());
    }
    if src_local {
        s.db.lock()
            .unwrap()
            .move_item(&src.id, new_parent, new_name)?;
        return Ok(());
    }
    let name = s
        .item(&src.id)
        .map(|i| i.name)
        .filter(|n| n == new_name)
        .is_none()
        .then_some(new_name);
    let parents = (old_parent != new_parent).then_some((old_parent, new_parent));
    let moved = s.backend.update(&src.id, name, parents)?;
    s.db.lock().unwrap().upsert(&moved)?;
    Ok(())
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

    #[test]
    fn temporary_files_stay_local() {
        for n in [
            ".~lock.relatorio.odt#",
            "~$planilha.xlsx",
            "lu12345.tmp",
            "a.txt~",
            ".directory",
            "x.part",
            ".notas.txt.swp",
        ] {
            assert!(local_only(n), "{n}");
        }
        for n in ["relatorio.odt", "temp.txt", "notas.md", "~foto.jpg"] {
            assert!(!local_only(n), "{n}");
        }
    }

    #[test]
    fn conflict_names() {
        let n = conflict_name("relatorio.odt");
        assert!(
            n.starts_with("relatorio (confli") && n.ends_with(").odt"),
            "{n}"
        );
        assert!(conflict_name("LEIAME").starts_with("LEIAME (confli"));
    }
}
