//! Mounts every account and keeps it in sync until stopped.

use crate::accounts::{Account, Delete, Download};
use crate::backend::Backend;
use crate::cache::Cache;
use crate::db::Db;
use crate::fs::CloudFs;
use crate::sync;
use anyhow::{Context, Result, bail};
use fuser::{BackgroundSession, Config, MountOption};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

pub struct Mounted {
    _session: BackgroundSession,
    threads: Vec<std::thread::JoinHandle<()>>,
    pub shared: Arc<crate::fs::Shared>,
    /// The last check with the cloud worked.
    pub online: Arc<AtomicBool>,
}

/// "Pause syncing" from the tray: no checks, uploads or downloads in the
/// background (files opened in the folder still download).
pub static PAUSED: AtomicBool = AtomicBool::new(false);

fn paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

pub fn is_mounted(path: &Path) -> bool {
    let target = path.display().to_string().replace(' ', "\\040");
    std::fs::read_to_string("/proc/self/mounts")
        .map(|m| {
            m.lines()
                .any(|l| l.split(' ').nth(1) == Some(target.as_str()))
        })
        .unwrap_or(false)
}

/// Leaves `path` as an empty folder ready to mount on: clears a mount left by a
/// crash, refuses a folder that holds the user's own files.
fn prepare_mountpoint(path: &Path) -> Result<()> {
    if is_mounted(path) {
        let _ = std::process::Command::new("fusermount3")
            .arg("-uz")
            .arg(path)
            .status();
    }
    std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    if std::fs::read_dir(path)?.next().is_some() {
        bail!(
            "{} is not empty; rust_cloud will not mount over existing files",
            path.display()
        );
    }
    Ok(())
}

/// Mounts one account. `stop` ends its sync loop; dropping the result unmounts.
pub fn mount(
    acc: &Account,
    backend: Arc<dyn Backend>,
    interval: Duration,
    stop: Arc<AtomicBool>,
) -> Result<Mounted> {
    let db = Db::open(&acc.db_path())?;
    if db.meta(sync::ROOT)?.is_none() {
        sync::sync(&db, backend.as_ref()).context("first listing")?;
    }
    let root = db.meta(sync::ROOT)?.context("no root folder")?;
    let quota = backend
        .account()
        .ok()
        .and_then(|a| Some((a.limit_bytes?, a.used_bytes.unwrap_or(0))));
    let mirror = acc.download == Download::All;
    // "Download everything" keeps every file: no eviction.
    let limit = if mirror {
        u64::MAX
    } else {
        crate::cache::DEFAULT_LIMIT
    };
    let cache = Arc::new(Cache::new(acc.cache_dir(), limit)?);
    let generation = Arc::new(AtomicU64::new(0));
    let fs = CloudFs::new(
        root,
        db,
        backend.clone(),
        cache,
        generation.clone(),
        quota,
        crate::fs::Options {
            delete_here_only: acc.delete == Delete::Here,
            download_all: mirror,
            mount: acc.mount.clone(),
        },
    );
    let shared = fs.shared();

    prepare_mountpoint(&acc.mount)?;
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(format!("rust_cloud:{}", acc.name)),
        MountOption::Subtype("rust_cloud".into()),
        MountOption::DefaultPermissions,
        MountOption::NoAtime,
        MountOption::NoDev,
        MountOption::NoSuid,
    ];
    config.n_threads = Some(4);
    let session = fuser::spawn_mount(fs, &acc.mount, &config)
        .with_context(|| format!("mounting {}", acc.mount.display()))?;

    let mut threads = Vec::new();

    // Sync loop with its own database connection.
    let sync_db = Db::open(&acc.db_path())?;
    let name = acc.name.clone();
    let (stop1, backend1, generation1) = (stop.clone(), backend.clone(), generation.clone());
    let online = Arc::new(AtomicBool::new(true));
    let online1 = online.clone();
    threads.push(std::thread::spawn(move || {
        // First check right away: the folder may have been down for a while.
        let mut waited = interval;
        while !stop1.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            waited += Duration::from_millis(250);
            if waited < interval || paused() {
                continue;
            }
            waited = Duration::ZERO;
            let r = sync::sync(&sync_db, backend1.as_ref());
            online1.store(r.is_ok(), Ordering::Relaxed);
            match r {
                Ok(r) if r.items > 0 => {
                    generation1.fetch_add(1, Ordering::Release);
                    eprintln!("{name}: {} changes", r.items);
                }
                Ok(_) => {}
                Err(e) => eprintln!("{name}: sync failed: {e:#}"),
            }
        }
    }));

    // Upload queue: sends changed files, retries later when offline.
    let (stop2, up) = (stop.clone(), shared.clone());
    threads.push(std::thread::spawn(move || {
        while !stop2.load(Ordering::Relaxed) {
            if paused() {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            match up.upload_next() {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => eprintln!("upload queue: {e:#}"),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }));

    // "Download everything": fetch what is missing, again after each change.
    // Files to keep here ("download everything", "keep on this device"):
    // fetched after every change.
    {
        let (stop3, m) = (stop.clone(), shared.clone());
        let name = acc.name.clone();
        let generation = generation.clone();
        threads.push(std::thread::spawn(move || {
            let mut seen = u64::MAX;
            while !stop3.load(Ordering::Relaxed) {
                let now = generation.load(Ordering::Acquire);
                if now != seen && !paused() {
                    seen = now;
                    let n = m.mirror_pass(&stop3);
                    if n > 0 {
                        eprintln!("{name}: downloaded {n} files");
                    }
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }));
    }

    // Backups of PC folders that go to this account.
    for b in crate::backup::Backups::load()
        .unwrap_or_default()
        .list
        .into_iter()
        .filter(|b| b.account == acc.id)
    {
        let engine = crate::backup::Engine::new(
            b,
            Db::open(&acc.db_path())?,
            backend.clone(),
            generation.clone(),
        );
        let stop4 = stop.clone();
        threads.push(std::thread::spawn(move || {
            crate::backup::run(engine, stop4)
        }));
    }

    Ok(Mounted {
        _session: session,
        threads,
        shared,
        online,
    })
}

impl Drop for Mounted {
    fn drop(&mut self) {
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
