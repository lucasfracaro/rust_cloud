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
        acc.delete == Delete::Here,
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
    threads.push(std::thread::spawn(move || {
        // First check right away: the folder may have been down for a while.
        let mut waited = interval;
        while !stop1.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            waited += Duration::from_millis(250);
            if waited < interval {
                continue;
            }
            waited = Duration::ZERO;
            match sync::sync(&sync_db, backend1.as_ref()) {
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
            match up.upload_next() {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => eprintln!("upload queue: {e:#}"),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }));

    // "Download everything": fetch what is missing, again after each change.
    if mirror {
        let (stop3, m) = (stop.clone(), shared);
        let name = acc.name.clone();
        threads.push(std::thread::spawn(move || {
            let mut seen = u64::MAX;
            while !stop3.load(Ordering::Relaxed) {
                let now = generation.load(Ordering::Acquire);
                if now != seen {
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

    Ok(Mounted {
        _session: session,
        threads,
    })
}

impl Drop for Mounted {
    fn drop(&mut self) {
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
