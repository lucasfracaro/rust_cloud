//! Mounts every account and keeps it in sync until stopped.

use crate::accounts::Account;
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
    sync_thread: Option<std::thread::JoinHandle<()>>,
}

fn is_mounted(path: &Path) -> bool {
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
    let cache = Arc::new(Cache::new(acc.cache_dir(), crate::cache::DEFAULT_LIMIT)?);
    let generation = Arc::new(AtomicU64::new(0));
    let fs = CloudFs::new(root, db, backend.clone(), cache, generation.clone(), quota);

    prepare_mountpoint(&acc.mount)?;
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(format!("rust_cloud:{}", acc.name)),
        MountOption::Subtype("rust_cloud".into()),
        MountOption::RO,
        MountOption::NoAtime,
        MountOption::NoDev,
        MountOption::NoSuid,
    ];
    config.n_threads = Some(4);
    let session = fuser::spawn_mount(fs, &acc.mount, &config)
        .with_context(|| format!("mounting {}", acc.mount.display()))?;

    // Sync loop with its own database connection.
    let sync_db = Db::open(&acc.db_path())?;
    let name = acc.name.clone();
    let sync_thread = std::thread::spawn(move || {
        let mut waited = Duration::ZERO;
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            waited += Duration::from_millis(250);
            if waited < interval {
                continue;
            }
            waited = Duration::ZERO;
            match sync::sync(&sync_db, backend.as_ref()) {
                Ok(r) if r.items > 0 => {
                    generation.fetch_add(1, Ordering::Release);
                    eprintln!("{name}: {} changes", r.items);
                }
                Ok(_) => {}
                Err(e) => eprintln!("{name}: sync failed: {e:#}"),
            }
        }
    });
    Ok(Mounted {
        _session: session,
        sync_thread: Some(sync_thread),
    })
}

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Some(t) = self.sync_thread.take() {
            let _ = t.join();
        }
    }
}
