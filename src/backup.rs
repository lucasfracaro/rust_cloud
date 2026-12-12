//! Backup of PC folders (Documents, Desktop, Pictures…) to a cloud, like the
//! Drive app on Windows. Each folder goes to `Computers/<this PC>/<folder>` in
//! one account and has a mode:
//!
//! - `sync`: both sides stay the same; deleting on one side deletes on the
//!   other (the PC's copy goes to the KDE trash, the cloud's to its trash).
//! - `here`: deleting on this computer keeps the cloud copy, which then exists
//!   only in the cloud. Deleting such a file in the cloud folder asks twice.
//!
//! Changes here are seen through inotify, changes in the cloud through the
//! account's change feed; a pass compares both sides with what they were at
//! the last pass (size and time here, version there). No hashing, no scanning
//! loop: a pass runs after a change, and once in a while to catch missed
//! events.

use crate::backend::{Backend, RemoteItem, is_online_document};
use crate::cache::version_of;
use crate::db::{BackupRec, Db};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Deleting on either side deletes on both.
    #[default]
    Sync,
    /// Deleting here keeps the cloud copy.
    Here,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Backup {
    /// The folder on this computer.
    pub path: PathBuf,
    /// Account id.
    pub account: String,
    #[serde(default)]
    pub mode: Mode,
    /// Cloud id of the folder it goes to (set on the first pass).
    #[serde(default)]
    pub remote: Option<String>,
}

impl Backup {
    /// Identifies the backup in the account's database.
    pub fn key(&self) -> String {
        self.path.display().to_string()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Backups {
    /// The same folder may go to more than one account (off by default).
    #[serde(default)]
    pub redundancy: bool,
    #[serde(default, rename = "backup")]
    pub list: Vec<Backup>,
}

fn file() -> PathBuf {
    crate::paths::config_dir().join("backups.toml")
}

impl Backups {
    pub fn load() -> Result<Self> {
        match std::fs::read_to_string(file()) {
            Ok(text) => toml::from_str(&text).context("reading backups.toml"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = file();
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    /// Adds a folder; refuses what would overlap or repeat.
    pub fn add(&mut self, b: Backup) -> Result<()> {
        if !b.path.is_absolute() || !b.path.is_dir() {
            bail!(
                "{} {}",
                crate::tr("Not a folder:", "Não é uma pasta:"),
                b.path.display()
            );
        }
        for other in &self.list {
            let nested = other.path.starts_with(&b.path) || b.path.starts_with(&other.path);
            if other.path == b.path && other.account == b.account {
                bail!(
                    "{}",
                    crate::tr(
                        "This folder already goes to that account.",
                        "Essa pasta já vai para essa conta."
                    )
                );
            }
            if other.path == b.path && !self.redundancy {
                bail!(
                    "{}",
                    crate::tr(
                        "This folder already goes to another account (turn on \"same folder in more than one cloud\" to allow it).",
                        "Essa pasta já vai para outra conta (ligue \"mesma pasta em mais de uma nuvem\" para permitir)."
                    )
                );
            }
            if nested && other.path != b.path && other.account == b.account {
                bail!(
                    "{} {}",
                    crate::tr("It overlaps with", "Ela se sobrepõe a"),
                    other.path.display()
                );
            }
        }
        if let Ok(accs) = crate::accounts::Accounts::load()
            && accs
                .list
                .iter()
                .any(|a| b.path.starts_with(&a.mount) || a.mount.starts_with(&b.path))
        {
            bail!(
                "{}",
                crate::tr(
                    "A cloud folder cannot be backed up.",
                    "Uma pasta de nuvem não pode ir para o backup."
                )
            );
        }
        self.list.push(b);
        Ok(())
    }
}

/// The folders the desktop calls Documents, Desktop, Pictures… (for the
/// setup window's suggestions).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn suggested_folders() -> Vec<PathBuf> {
    ["DOCUMENTS", "DESKTOP", "PICTURES", "MUSIC", "VIDEOS"]
        .iter()
        .filter_map(|kind| {
            let out = std::process::Command::new("xdg-user-dir")
                .arg(kind)
                .output()
                .ok()?;
            let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            let home = PathBuf::from(std::env::var_os("HOME")?);
            (p.is_dir() && p != home).then_some(p)
        })
        .collect()
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "Linux".into())
}

/// Names never backed up: temporary and lock files, trash folders, our own
/// partial downloads.
fn skip_name(name: &str) -> bool {
    crate::fs::local_only(name) || name.starts_with(".Trash")
}

#[derive(Debug, Clone, Copy)]
struct LocalInfo {
    is_dir: bool,
    size: u64,
    mtime: i64,
}

fn stat(path: &Path) -> Option<LocalInfo> {
    let m = std::fs::symlink_metadata(path).ok()?;
    if m.file_type().is_symlink() {
        return None;
    }
    Some(LocalInfo {
        is_dir: m.is_dir(),
        size: if m.is_dir() { 0 } else { m.len() },
        mtime: m.mtime() * 1_000_000_000 + m.mtime_nsec(),
    })
}

fn walk_local(root: &Path) -> HashMap<String, LocalInfo> {
    let mut out = HashMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if skip_name(&name) {
                continue;
            }
            let Some(info) = stat(&e.path()) else {
                continue;
            };
            let r = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if info.is_dir {
                stack.push((e.path(), r.clone()));
            }
            out.insert(r, info);
        }
    }
    out
}

fn walk_remote(db: &Db, root: &str) -> Result<HashMap<String, RemoteItem>> {
    let mut out = HashMap::new();
    let mut stack = vec![(root.to_string(), String::new())];
    while let Some((id, rel)) = stack.pop() {
        for e in db.children(&id)? {
            if e.state == "local"
                || is_online_document(&e.mime, e.is_dir)
                || skip_name(&e.local_name)
            {
                continue;
            }
            let Some(item) = db.get(&e.id)? else {
                continue;
            };
            let r = if rel.is_empty() {
                e.local_name.clone()
            } else {
                format!("{rel}/{}", e.local_name)
            };
            if e.is_dir {
                stack.push((e.id.clone(), r.clone()));
            }
            out.insert(r, item);
        }
    }
    Ok(out)
}

fn parent_rel(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn name_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(_, n)| n).unwrap_or(rel)
}

/// Sends a file or folder of this computer to the KDE trash (never deletes
/// it outright). False if no trash tool worked.
fn trash_local(path: &Path) -> bool {
    let url = crate::desktop::file_url(path);
    let tries: [(&str, Vec<&std::ffi::OsStr>); 2] = [
        (
            "kioclient",
            vec![
                "--noninteractive".as_ref(),
                "move".as_ref(),
                url.as_ref(),
                "trash:/".as_ref(),
            ],
        ),
        ("gio", vec!["trash".as_ref(), path.as_os_str()]),
    ];
    for (cmd, args) in tries {
        if std::process::Command::new(cmd)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            && !path.exists()
        {
            return true;
        }
    }
    false
}

/// What a pass did, for the log.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub sent: usize,
    pub fetched: usize,
    pub deleted_cloud: usize,
    pub deleted_here: usize,
    pub conflicts: usize,
}

impl Report {
    fn any(&self) -> bool {
        *self != Report::default()
    }
}

pub struct Engine {
    pub backup: Backup,
    db: Db,
    backend: Arc<dyn Backend>,
    generation: Arc<AtomicU64>,
    /// Writes the cloud folder's id to backups.toml (off in tests).
    save_remote: bool,
    /// How files here are deleted (the KDE trash; tests delete outright).
    trash: fn(&Path) -> bool,
}

impl Engine {
    pub fn new(
        backup: Backup,
        db: Db,
        backend: Arc<dyn Backend>,
        generation: Arc<AtomicU64>,
    ) -> Self {
        Engine {
            backup,
            db,
            backend,
            generation,
            save_remote: true,
            trash: trash_local,
        }
    }

    fn key(&self) -> String {
        self.backup.key()
    }

    /// A folder named `name` under `parent`, created if missing.
    fn folder(&self, parent: &str, name: &str) -> Result<String> {
        if let Some(e) = self
            .db
            .children(parent)?
            .into_iter()
            .find(|e| e.is_dir && e.local_name == name && e.state != "local")
        {
            return Ok(e.id);
        }
        let item = self.backend.create(parent, name, true)?;
        self.db.upsert(&item)?;
        Ok(item.id)
    }

    /// The cloud folder this backup goes to: `Computers/<PC>/<folder>`.
    fn remote_root(&mut self) -> Result<String> {
        if let Some(id) = &self.backup.remote
            && self.db.get(id)?.is_some()
        {
            return Ok(id.clone());
        }
        if self.backup.remote.is_some() {
            eprintln!(
                "{}: cloud folder gone, sending everything again",
                self.key()
            );
        }
        // A new start (just added, added again, or its cloud folder was
        // deleted): records of an earlier backup of this folder no longer
        // say anything, and must never delete files here.
        self.db.backup_clear(&self.key())?;
        let root = self
            .db
            .meta(crate::sync::ROOT)?
            .context("account not listed yet")?;
        let computers = self.folder(&root, crate::tr("Computers", "Computadores"))?;
        let pc = self.folder(&computers, &hostname())?;
        let name = self
            .backup
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Home".into());
        // Another folder with the same name (two "Documents") gets "Documents (2)".
        let others: HashSet<String> = Backups::load()
            .map(|a| a.list)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| b.path != self.backup.path)
            .filter_map(|b| b.remote)
            .collect();
        let mut n = 1;
        let id = loop {
            let candidate = if n == 1 {
                name.clone()
            } else {
                format!("{name} ({n})")
            };
            let id = self.folder(&pc, &candidate)?;
            if !others.contains(&id) {
                break id;
            }
            n += 1;
        };
        self.backup.remote = Some(id.clone());
        if !self.save_remote {
            return Ok(id);
        }
        let mut all = Backups::load()?;
        for b in all.list.iter_mut() {
            if b.path == self.backup.path && b.account == self.backup.account {
                b.remote = Some(id.clone());
            }
        }
        all.save()?;
        Ok(id)
    }

    fn record(
        &self,
        rel: &str,
        item: &RemoteItem,
        local: Option<LocalInfo>,
        gone: bool,
    ) -> Result<()> {
        let l = local.unwrap_or(LocalInfo {
            is_dir: item.is_dir,
            size: 0,
            mtime: 0,
        });
        self.db.backup_put(
            &self.key(),
            rel,
            &BackupRec {
                id: item.id.clone(),
                is_dir: item.is_dir,
                size: l.size,
                mtime: l.mtime,
                version: if item.is_dir {
                    String::new()
                } else {
                    version_of(item)
                },
                gone,
            },
        )
    }

    fn upload_new(&self, parent: &str, rel: &str, path: &Path, is_dir: bool) -> Result<RemoteItem> {
        let created = self.backend.create(parent, name_of(rel), is_dir)?;
        let item = if is_dir {
            created
        } else {
            self.backend.upload(&created.id, path)?
        };
        self.db.upsert(&item)?;
        Ok(item)
    }

    fn download(&self, item: &RemoteItem, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let part = path.with_file_name(format!(
            ".{}.rust_cloud.part",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&part)?;
            let size = item.size.unwrap_or(0);
            let mut off = 0;
            while off < size {
                let len = (size - off).min(8 << 20);
                let data = self.backend.download(&item.id, off, len)?;
                if data.is_empty() {
                    bail!("download stopped at {off} of {size} bytes");
                }
                f.write_all(&data)?;
                off += data.len() as u64;
            }
            f.sync_all()?;
        }
        std::fs::rename(&part, path)?;
        Ok(())
    }

    /// Compares both sides and brings them together. `stop` ends it early.
    pub fn pass(&mut self, stop: &AtomicBool) -> Result<Report> {
        let root_id = self.remote_root()?;
        let key = self.key();
        let base = self.backup.path.clone();
        if !base.is_dir() {
            bail!("{} is missing", base.display());
        }
        let local = walk_local(&base);
        let remote = walk_remote(&self.db, &root_id)?;
        let recs = self.db.backup_records(&key)?;
        let sync = self.backup.mode == Mode::Sync;

        // Safety: a pass that would delete most files here (the cloud folder
        // was emptied, the account changed…) deletes nothing here.
        let would_delete_here = recs
            .iter()
            .filter(|(rel, rec)| {
                !rec.gone && !rec.is_dir && local.contains_key(*rel) && !remote.contains_key(*rel)
            })
            .count();
        let files_here = local.values().filter(|l| !l.is_dir).count();
        let delete_here_ok = !sync || would_delete_here < 20 || would_delete_here * 2 < files_here;
        if !delete_here_ok {
            crate::notify::notice(
                &format!(
                    "{} {}",
                    crate::tr("Backup paused:", "Backup pausado:"),
                    base.display()
                ),
                crate::tr(
                    "Most files of this folder are gone from the cloud. Nothing was deleted here; check the cloud folder.",
                    "A maioria dos arquivos desta pasta sumiu da nuvem. Nada foi apagado aqui; confira a pasta na nuvem.",
                ),
                "dialog-warning",
            );
        }

        let mut rels: Vec<&String> = local
            .keys()
            .chain(remote.keys())
            .chain(recs.keys())
            .collect();
        rels.sort_by_key(|r| (r.matches('/').count(), r.as_str()));
        rels.dedup();

        // Cloud id of each folder, for creating things inside it.
        let mut ids: HashMap<String, String> = remote
            .iter()
            .filter(|(_, r)| r.is_dir)
            .map(|(rel, r)| (rel.clone(), r.id.clone()))
            .collect();
        ids.insert(String::new(), root_id.clone());
        let mut done_under: HashSet<String> = HashSet::new();
        let mut report = Report::default();

        for rel in rels {
            if stop.load(Ordering::Relaxed) || crate::daemon::PAUSED.load(Ordering::Relaxed) {
                break;
            }
            if done_under.iter().any(|d| rel.starts_with(&format!("{d}/"))) {
                continue;
            }
            let path = base.join(rel);
            let l = local.get(rel).copied();
            let r = remote.get(rel);
            let rec = recs.get(rel);
            let parent_id = ids.get(parent_rel(rel)).cloned();
            let result: Result<()> = (|| {
                match (l, r, rec) {
                    // New here (or back after being deleted here).
                    (Some(l), None, None) | (Some(l), None, Some(BackupRec { gone: true, .. })) => {
                        let Some(parent) = parent_id else {
                            return Ok(());
                        };
                        let item = self.upload_new(&parent, rel, &path, l.is_dir)?;
                        if l.is_dir {
                            ids.insert(rel.clone(), item.id.clone());
                        }
                        self.record(rel, &item, Some(l), false)?;
                        report.sent += !l.is_dir as usize;
                    }
                    // Deleted in the cloud.
                    (Some(l), None, Some(rec)) => {
                        let changed_here =
                            !l.is_dir && (l.size != rec.size || l.mtime != rec.mtime);
                        if sync && !changed_here {
                            if delete_here_ok {
                                if (self.trash)(&path) {
                                    self.db.backup_del(&key, rel)?;
                                    report.deleted_here += 1;
                                    if l.is_dir {
                                        done_under.insert(rel.clone());
                                    }
                                } else {
                                    eprintln!("{}: could not move to the trash", path.display());
                                }
                            }
                        } else {
                            // "Here" mode, or changed here since: send it again.
                            let Some(parent) = parent_id else {
                                return Ok(());
                            };
                            let item = self.upload_new(&parent, rel, &path, l.is_dir)?;
                            if l.is_dir {
                                ids.insert(rel.clone(), item.id.clone());
                            }
                            self.record(rel, &item, Some(l), false)?;
                            report.sent += !l.is_dir as usize;
                        }
                    }
                    (Some(l), Some(r), rec) => {
                        if l.is_dir != r.is_dir {
                            eprintln!(
                                "{rel}: a file on one side, a folder on the other; left alone"
                            );
                            return Ok(());
                        }
                        if l.is_dir {
                            ids.insert(rel.clone(), r.id.clone());
                            self.record(rel, r, Some(l), false)?;
                            return Ok(());
                        }
                        let (changed_here, changed_there) = match rec {
                            Some(rec) if !rec.gone => (
                                l.size != rec.size || l.mtime != rec.mtime,
                                rec.id != r.id || rec.version != version_of(r),
                            ),
                            // Made again here after being deleted here: the new one is sent.
                            Some(_) => (true, false),
                            // First time both sides are seen: same size = same file.
                            _ => (Some(l.size) != r.size, false),
                        };
                        match (changed_here, changed_there) {
                            (false, false) => {
                                if rec.is_none_or(|x| x.gone) {
                                    self.record(rel, r, Some(l), false)?;
                                }
                            }
                            (true, false) => {
                                let item = self.backend.upload(&r.id, &path)?;
                                self.db.upsert(&item)?;
                                self.record(rel, &item, Some(l), false)?;
                                report.sent += 1;
                            }
                            (false, true) => {
                                self.download(r, &path)?;
                                self.record(rel, r, stat(&path), false)?;
                                report.fetched += 1;
                            }
                            (true, true) => {
                                // Changed on both sides: ours becomes a
                                // "(conflict …)" copy, sent on the next pass.
                                let copy =
                                    path.with_file_name(crate::fs::conflict_name(name_of(rel)));
                                std::fs::rename(&path, &copy)?;
                                self.download(r, &path)?;
                                self.record(rel, r, stat(&path), false)?;
                                report.conflicts += 1;
                                crate::notify::notice(
                                    &format!(
                                        "{}: {}",
                                        crate::tr("Conflict", "Conflito"),
                                        name_of(rel)
                                    ),
                                    &format!(
                                        "{} \"{}\".",
                                        crate::tr(
                                            "It changed in the cloud and here. Both were kept; yours is",
                                            "Ele mudou na nuvem e aqui. As duas versões foram guardadas; a sua é"
                                        ),
                                        copy.file_name().unwrap_or_default().to_string_lossy()
                                    ),
                                    "dialog-information",
                                );
                            }
                        }
                    }
                    // Only in the cloud, never seen here: new from the cloud.
                    (None, Some(r), None) => {
                        if r.is_dir {
                            std::fs::create_dir_all(&path)?;
                        } else {
                            self.download(r, &path)?;
                        }
                        self.record(rel, r, stat(&path), false)?;
                        report.fetched += !r.is_dir as usize;
                    }
                    // Deleted here earlier in "here" mode: stays only in the cloud.
                    (None, Some(_), Some(BackupRec { gone: true, .. })) => {}
                    // Deleted here.
                    (None, Some(r), Some(rec)) => {
                        let changed_there =
                            !r.is_dir && (rec.id != r.id || rec.version != version_of(r));
                        if !sync {
                            self.record(rel, r, None, true)?;
                        } else if changed_there {
                            // edited in the cloud meanwhile: bring it back
                            self.download(r, &path)?;
                            self.record(rel, r, stat(&path), false)?;
                            report.fetched += 1;
                        } else {
                            self.backend.trash(&r.id)?;
                            self.db.remove(&r.id)?;
                            self.db.backup_del(&key, rel)?;
                            report.deleted_cloud += 1;
                            if r.is_dir {
                                done_under.insert(rel.clone());
                            }
                        }
                    }
                    // Gone from both sides.
                    (None, None, Some(_)) => self.db.backup_del(&key, rel)?,
                    (None, None, None) => {}
                }
                Ok(())
            })();
            if let Err(e) = result {
                eprintln!("backup {rel}: {e:#}");
            }
        }
        if report.any() {
            self.generation.fetch_add(1, Ordering::Release);
        }
        Ok(report)
    }
}

/// Watches the folder and runs passes until `stop`: after changes here (2 s
/// after the last one), after changes in the cloud, and every 15 minutes.
pub fn run(mut engine: Engine, stop: Arc<AtomicBool>) {
    let mut inotify = inotify::Inotify::init().ok();
    let mut seen_gen = u64::MAX;
    let mut last_event: Option<Instant> = None;
    let mut last_pass: Option<Instant> = None;
    let mut buf = [0u8; 8192];
    let watch_mask = inotify::WatchMask::CREATE
        | inotify::WatchMask::DELETE
        | inotify::WatchMask::CLOSE_WRITE
        | inotify::WatchMask::MOVED_FROM
        | inotify::WatchMask::MOVED_TO
        | inotify::WatchMask::DELETE_SELF;
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(500));
        if let Some(ino) = inotify.as_mut()
            && let Ok(events) = ino.read_events(&mut buf)
        {
            let ours = |name: Option<&std::ffi::OsStr>| {
                name.is_some_and(|n| skip_name(&n.to_string_lossy()))
            };
            if events.into_iter().any(|e| !ours(e.name)) {
                last_event = Some(Instant::now());
            }
        }
        if crate::daemon::PAUSED.load(Ordering::Relaxed) {
            continue;
        }
        let generation = engine.generation.load(Ordering::Acquire);
        let due = seen_gen != generation
            || last_event.is_some_and(|t| t.elapsed() > Duration::from_secs(2))
            || last_pass.is_none_or(|t| t.elapsed() > Duration::from_secs(15 * 60));
        if !due {
            continue;
        }
        seen_gen = generation;
        last_event = None;
        last_pass = Some(Instant::now());
        match engine.pass(&stop) {
            Ok(r) if r.any() => {
                eprintln!("backup {}: {r:?}", engine.backup.path.display());
                // our own changes bumped the generation: not a reason for another pass
                seen_gen = engine.generation.load(Ordering::Acquire);
            }
            Ok(_) => {}
            Err(e) => eprintln!("backup {}: {e:#}", engine.backup.path.display()),
        }
        // Watch every folder (adding a watch twice is harmless).
        if let Some(ino) = inotify.as_mut() {
            let mut dirs = vec![engine.backup.path.clone()];
            while let Some(d) = dirs.pop() {
                let _ = ino.watches().add(&d, watch_mask);
                if let Ok(rd) = std::fs::read_dir(&d) {
                    for e in rd.flatten() {
                        if e.file_type().is_ok_and(|t| t.is_dir())
                            && !skip_name(&e.file_name().to_string_lossy())
                        {
                            dirs.push(e.path());
                        }
                    }
                }
            }
        }
    }
}

/// Deleting, in the cloud folder, an item of a "here" backup that no longer
/// exists on this computer deletes its only copy: asks twice. True = go on.
pub fn confirm_cloud_only_delete(name: &str) -> bool {
    let ask = |kind: &str, text: String| {
        std::process::Command::new("kdialog")
            .args(["--title", "rust_cloud", kind, &text])
            .status()
            .is_ok_and(|s| s.success())
    };
    ask(
        "--warningcontinuecancel",
        format!(
            "\"{name}\" {}",
            crate::tr(
                "exists only in the cloud (it was deleted from this computer). Deleting it removes it from both.",
                "existe só na nuvem (foi apagado deste computador). Apagar remove ele dos dois lugares."
            )
        ),
    ) && ask(
        "--warningyesno",
        format!(
            "{} \"{name}\"? {}",
            crate::tr("Really delete", "Apagar mesmo"),
            crate::tr(
                "It goes to the cloud's trash and is not on this computer.",
                "Ele vai para a lixeira da nuvem e não está neste computador."
            )
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_and_repeated_folders_are_refused() {
        let dir = std::env::temp_dir().join(format!("rc-bk-{}", std::process::id()));
        let docs = dir.join("Docs");
        std::fs::create_dir_all(docs.join("sub")).unwrap();
        let b = |p: &Path, acc: &str| Backup {
            path: p.to_path_buf(),
            account: acc.into(),
            mode: Mode::Sync,
            remote: None,
        };
        let mut all = Backups::default();
        all.add(b(&docs, "a")).unwrap();
        assert!(all.add(b(&docs, "a")).is_err());
        assert!(all.add(b(&docs.join("sub"), "a")).is_err());
        // another account: only with redundancy on
        assert!(all.add(b(&docs, "b")).is_err());
        all.redundancy = true;
        all.add(b(&docs, "b")).unwrap();
        assert!(all.add(b(Path::new("relative"), "a")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn rm(p: &Path) -> bool {
        if p.is_dir() {
            std::fs::remove_dir_all(p).is_ok()
        } else {
            std::fs::remove_file(p).is_ok()
        }
    }

    struct World {
        dir: PathBuf,
        pc: PathBuf,
        cloud: PathBuf,
        backend: Arc<crate::backend::localdir::LocalDir>,
        engine: Engine,
        stop: AtomicBool,
    }

    impl World {
        fn new(tag: &str, mode: Mode) -> World {
            let dir = std::env::temp_dir().join(format!("rc-bk-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let (pc, cloud) = (dir.join("Documents"), dir.join("cloud"));
            std::fs::create_dir_all(pc.join("sub")).unwrap();
            std::fs::create_dir_all(&cloud).unwrap();
            std::fs::write(pc.join("a.txt"), "one").unwrap();
            std::fs::write(pc.join("sub/b.txt"), "two").unwrap();
            let backend = Arc::new(crate::backend::localdir::LocalDir::new(&cloud));
            let db = Db::open(&dir.join("state.db")).unwrap();
            crate::sync::sync(&db, backend.as_ref()).unwrap();
            let mut engine = Engine::new(
                Backup {
                    path: pc.clone(),
                    account: "t".into(),
                    mode,
                    remote: None,
                },
                db,
                backend.clone(),
                Arc::new(AtomicU64::new(0)),
            );
            engine.save_remote = false;
            engine.trash = rm;
            World {
                dir,
                pc,
                cloud,
                backend,
                engine,
                stop: AtomicBool::new(false),
            }
        }

        fn remote(&self) -> PathBuf {
            let computers = self.cloud.join(crate::tr("Computers", "Computadores"));
            let pc = std::fs::read_dir(computers)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            pc.join("Documents")
        }

        /// Something changed in the cloud: the account's sync sees it, then a pass.
        fn pass(&mut self) -> Report {
            crate::sync::sync(&self.engine.db, self.backend.as_ref()).unwrap();
            self.engine.pass(&self.stop).unwrap()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_default()
    }

    #[test]
    fn sync_mode_goes_both_ways() {
        let mut w = World::new("sync", Mode::Sync);
        let r = w.pass();
        assert_eq!(r.sent, 2);
        let remote = w.remote();
        assert_eq!(read(&remote.join("sub/b.txt")), "two");
        assert_eq!(w.pass(), Report::default(), "a second pass does nothing");

        // changed here → sent
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(w.pc.join("a.txt"), "one more").unwrap();
        assert_eq!(w.pass().sent, 1);
        assert_eq!(read(&remote.join("a.txt")), "one more");

        // new in the cloud → fetched; changed in the cloud → fetched
        std::fs::write(remote.join("c.txt"), "three").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(remote.join("sub/b.txt"), "two edited").unwrap();
        assert_eq!(w.pass().fetched, 2);
        assert_eq!(read(&w.pc.join("c.txt")), "three");
        assert_eq!(read(&w.pc.join("sub/b.txt")), "two edited");

        // deleted here → deleted in the cloud
        std::fs::remove_file(w.pc.join("c.txt")).unwrap();
        assert_eq!(w.pass().deleted_cloud, 1);
        assert!(!remote.join("c.txt").exists());

        // deleted in the cloud → deleted here
        std::fs::remove_file(remote.join("a.txt")).unwrap();
        assert_eq!(w.pass().deleted_here, 1);
        assert!(!w.pc.join("a.txt").exists());

        // changed on both sides → both kept
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(w.pc.join("sub/b.txt"), "mine").unwrap();
        std::fs::write(remote.join("sub/b.txt"), "theirs").unwrap();
        assert_eq!(w.pass().conflicts, 1);
        assert_eq!(read(&w.pc.join("sub/b.txt")), "theirs");
        let names: Vec<String> = std::fs::read_dir(w.pc.join("sub"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(
                |n| n.contains(&format!("({}", crate::tr("conflict", "conflito")))
                    && n.ends_with(".txt")
            ),
            "{names:?}"
        );
        w.pass();
        assert_eq!(std::fs::read_dir(remote.join("sub")).unwrap().count(), 2);
    }

    #[test]
    fn here_mode_keeps_the_cloud_copy() {
        let mut w = World::new("here", Mode::Here);
        w.pass();
        let remote = w.remote();
        std::fs::remove_file(w.pc.join("a.txt")).unwrap();
        assert_eq!(w.pass(), Report::default());
        assert_eq!(read(&remote.join("a.txt")), "one", "still in the cloud");
        assert_eq!(w.pass(), Report::default(), "and not fetched back");
        let id = w.engine.db.backup_records(&w.engine.key()).unwrap()["a.txt"]
            .id
            .clone();
        assert!(w.engine.db.backup_of_id(&id).unwrap().unwrap().2);

        // deleted in the cloud while still here → sent again
        std::fs::remove_file(remote.join("sub/b.txt")).unwrap();
        assert_eq!(w.pass().sent, 1);
        assert_eq!(read(&remote.join("sub/b.txt")), "two");

        // the same name created again here → sent again
        std::fs::write(w.pc.join("a.txt"), "new").unwrap();
        assert_eq!(w.pass().sent, 1);
        assert_eq!(read(&remote.join("a.txt")), "new");
    }

    #[test]
    fn an_emptied_cloud_folder_deletes_nothing_here() {
        let mut w = World::new("empty", Mode::Sync);
        for i in 0..30 {
            std::fs::write(w.pc.join(format!("f{i}")), "x").unwrap();
        }
        w.pass();
        let remote = w.remote();
        for i in 0..30 {
            std::fs::remove_file(remote.join(format!("f{i}"))).unwrap();
        }
        std::fs::remove_file(remote.join("a.txt")).unwrap();
        assert_eq!(w.pass().deleted_here, 0);
        assert!(w.pc.join("f0").exists());
    }

    #[test]
    fn added_again_never_deletes_here() {
        let mut w = World::new("again", Mode::Sync);
        w.pass();
        // stopped, its cloud files deleted, then added again
        std::fs::remove_file(w.remote().join("a.txt")).unwrap();
        w.engine.backup.remote = None;
        let r = w.pass();
        assert_eq!((r.deleted_here, r.sent), (0, 1));
        assert!(w.pc.join("a.txt").exists());
    }

    #[test]
    fn skips_temporary_files() {
        assert!(skip_name(".~lock.x.odt#"));
        assert!(skip_name(".a.txt.rust_cloud.part"));
        assert!(skip_name(".Trash-1000"));
        assert!(!skip_name("report.pdf"));
    }
}
