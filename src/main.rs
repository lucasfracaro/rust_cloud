//! rust_cloud: your clouds as folders on the Linux desktop.

mod accounts;
mod auth;
mod backend;
mod backup;
mod cache;
mod daemon;
mod db;
mod desktop;
mod fs;
#[cfg(feature = "gui")]
mod gui;
mod notify;
mod paths;
mod secrets;
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
mod setup;
mod sync;
mod tray;

use accounts::{Account, Accounts, Delete, Download};
use anyhow::{Context, Result, bail};
use backend::Backend;
use clap::{Parser, Subcommand};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Portuguese when the system speaks it, English otherwise.
pub fn is_pt() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
        .is_some_and(|l| l.starts_with("pt"))
}

/// The text in the user's language.
pub fn tr<'a>(en: &'a str, pt: &'a str) -> &'a str {
    if is_pt() { pt } else { en }
}

#[derive(Parser)]
#[command(
    name = "rust_cloud",
    version,
    about = "Your clouds as folders on the Linux desktop"
)]
struct Cli {
    /// Without a command: opens the setup window.
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Manage connected clouds.
    #[command(subcommand)]
    Account(AccountCmd),
    /// Fetch what changed in the cloud (all accounts, or one).
    Sync { account: Option<String> },
    /// Keep syncing every few seconds until stopped.
    Watch {
        #[arg(long, default_value_t = 30)]
        interval: u64,
    },
    /// List a folder from the local copy (no network). PATH starts with the
    /// account name, e.g. "Google Drive/Documents".
    Ls {
        path: Option<String>,
        /// Long format: state, size, date.
        #[arg(short, long)]
        long: bool,
    },
    /// Accounts, item counts and last sync.
    Status,
    /// Mount every account (or one) as a folder and keep it in sync, until
    /// stopped. This is what the background service runs.
    Daemon {
        account: Option<String>,
        #[arg(long, default_value_t = 30)]
        interval: u64,
    },
    /// The background service (systemd user unit).
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Opens the setup window.
    Setup,
    /// "Keep on this device": download these files or folders and keep them.
    Keep {
        #[arg(required = true)]
        paths: Vec<std::path::PathBuf>,
    },
    /// "Free up space": drop the copies on this computer; they stay in the cloud.
    Free {
        #[arg(required = true)]
        paths: Vec<std::path::PathBuf>,
    },
    /// Back up folders of this computer (Documents, Desktop…) to a cloud.
    #[command(subcommand)]
    Backup(BackupCmd),
}

#[derive(Subcommand)]
enum BackupCmd {
    /// Folders backed up and where they go.
    List,
    /// Back up a folder. It goes to Computers/<this PC>/<folder> in the account.
    Add {
        path: std::path::PathBuf,
        /// Account name or id (default: the only one).
        #[arg(long)]
        account: Option<String>,
        /// sync: deleting on either side deletes on both; here: deleting on
        /// this computer keeps the cloud copy.
        #[arg(long, value_enum, default_value_t = backup::Mode::Sync)]
        mode: backup::Mode,
    },
    /// Change a folder's mode.
    Set {
        path: std::path::PathBuf,
        #[arg(long, value_enum)]
        mode: backup::Mode,
    },
    /// Stop backing up a folder (nothing is deleted, here or in the cloud).
    Remove {
        path: std::path::PathBuf,
        #[arg(long)]
        account: Option<String>,
    },
    /// Allow the same folder in more than one cloud (off by default).
    Redundancy {
        #[arg(action = clap::ArgAction::Set)]
        on: bool,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Install, enable and start it.
    Install,
    /// Stop, disable and remove it.
    Uninstall,
}

#[derive(Subcommand)]
enum AccountCmd {
    /// Connect a cloud: opens the browser to sign in.
    Add {
        /// gdrive, or localdir to try with a local folder (more providers
        /// come through rclone)
        provider: String,
        /// Folder name; default: the provider's name.
        #[arg(long)]
        name: Option<String>,
        /// localdir only: the folder that plays the cloud.
        #[arg(long)]
        path: Option<std::path::PathBuf>,
        /// Where the files show up; default: ~/Clouds/NAME (~/Nuvens/NAME in Portuguese).
        #[arg(long)]
        folder: Option<std::path::PathBuf>,
        /// Bring files when opened (on-demand) or keep everything here (all).
        #[arg(long, value_enum, default_value_t)]
        download: Download,
        /// Deleting in the folder deletes in the cloud too (cloud), or only
        /// frees the space here and keeps the file in the cloud (here).
        #[arg(long, value_enum, default_value_t)]
        delete: Delete,
    },
    List,
    /// Change how an account works.
    Set {
        account: String,
        #[arg(long, value_enum)]
        download: Option<Download>,
        #[arg(long, value_enum)]
        delete: Option<Delete>,
        /// Move the folder where the files show up.
        #[arg(long)]
        folder: Option<std::path::PathBuf>,
    },
    /// Disconnect an account and delete its local data.
    Remove {
        account: String,
    },
}

fn open_backend(acc: &Account) -> Result<Arc<dyn Backend>> {
    match acc.provider.as_str() {
        "gdrive" => {
            let token = secrets::lookup(&acc.secret_key())?.with_context(|| {
                format!(
                    "{} is not signed in; run: rust_cloud account add gdrive",
                    acc.name
                )
            })?;
            Ok(Arc::new(backend::gdrive::GDrive::new(
                auth::ClientConfig::load()?,
                token,
            )))
        }
        "localdir" => Ok(Arc::new(backend::localdir::LocalDir::new(
            acc.source
                .clone()
                .context("localdir account without a path")?,
        ))),
        other => bail!(
            "{} is not supported yet; it will come through rclone (stage E5)",
            accounts::provider_label(other).unwrap_or(other)
        ),
    }
}

fn human(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", units[u])
    }
}

fn sync_one(acc: &Account) -> Result<()> {
    let db = db::Db::open(&acc.db_path())?;
    let b = open_backend(acc)?;
    let r = sync::sync(&db, b.as_ref())?;
    if r.full {
        println!("{}: full listing, {} items", acc.name, r.items);
    } else if r.items > 0 {
        println!("{}: {} changes", acc.name, r.items);
    }
    Ok(())
}

struct AddOpts {
    folder: Option<std::path::PathBuf>,
    download: Download,
    delete: Delete,
}

fn add_localdir(name: Option<String>, path: Option<std::path::PathBuf>, o: AddOpts) -> Result<()> {
    let mut accs = Accounts::load()?;
    let path = std::fs::canonicalize(path.context("localdir needs --path FOLDER")?)?;
    let mut acc = accs.new_account("localdir", name.as_deref(), None)?;
    acc.source = Some(path.clone());
    acc.email = Some(path.display().to_string());
    acc.download = o.download;
    acc.delete = o.delete;
    if let Some(f) = o.folder {
        if let Some(p) = setup::folder_problem(&f, None) {
            bail!("{p}");
        }
        acc.mount = f;
    }
    accs.list.push(acc.clone());
    accs.save()?;
    println!("Added \"{}\" ({}).", acc.name, acc.mount.display());
    Ok(())
}

fn add(provider: &str, name: Option<String>, o: AddOpts) -> Result<()> {
    if accounts::provider_label(provider).is_none() {
        let known: Vec<_> = accounts::PROVIDERS.iter().map(|p| p.0).collect();
        bail!("unknown provider {provider}; known: {}", known.join(", "));
    }
    if provider != "gdrive" {
        bail!("{provider} comes in a later stage (through rclone)");
    }
    let signed = setup::sign_in_google(|url| {
        eprintln!(
            "Opening the browser to sign in to Google. If it does not open, visit:\n\n{url}\n"
        )
    })?;
    if let Some(existing) = setup::existing(provider, &signed.email)? {
        setup::save_google(
            signed,
            &existing.name,
            existing.mount.clone(),
            existing.download,
            existing.delete,
        )?;
        println!("{} was already connected; sign-in renewed.", existing.name);
        return Ok(());
    }
    let accs = Accounts::load()?;
    let draft = accs.new_account(provider, name.as_deref(), Some(&signed.email))?;
    let mount = o.folder.unwrap_or(draft.mount);
    let email = signed.email.clone();
    let acc = setup::save_google(signed, &draft.name, mount, o.download, o.delete)?;
    println!(
        "Connected {email} as \"{}\" ({}).",
        acc.name,
        acc.mount.display()
    );
    let _ = setup::apply_service();
    Ok(())
}

fn set(
    key: &str,
    download: Option<Download>,
    delete: Option<Delete>,
    folder: Option<std::path::PathBuf>,
) -> Result<()> {
    let mut acc = Accounts::load()?
        .find(key)
        .cloned()
        .with_context(|| format!("no account {key}"))?;
    if let Some(d) = download {
        acc.download = d;
    }
    if let Some(d) = delete {
        acc.delete = d;
    }
    if let Some(f) = folder {
        acc.mount = f;
    }
    setup::update(&acc)?;
    println!(
        "{}: download {:?}, delete {:?}, folder {}",
        acc.name,
        acc.download,
        acc.delete,
        acc.mount.display()
    );
    if desktop::unit_path().exists() {
        setup::apply_service()?;
    }
    Ok(())
}

fn remove(key: &str) -> Result<()> {
    let acc = Accounts::load()?
        .find(key)
        .cloned()
        .with_context(|| format!("no account {key}"))?;
    setup::remove(&acc)?;
    if desktop::unit_path().exists() {
        let _ = setup::apply_service();
    }
    println!("Disconnected {}.", acc.name);
    Ok(())
}

fn ls(path: Option<String>, long: bool) -> Result<()> {
    let accs = Accounts::load()?;
    let Some(path) = path.filter(|p| !p.trim_matches('/').is_empty()) else {
        for a in &accs.list {
            println!("{}/", a.name);
        }
        return Ok(());
    };
    let path = path.trim_matches('/');
    let (head, rest) = path.split_once('/').unwrap_or((path, ""));
    let acc = accs
        .find(head)
        .with_context(|| format!("no account {head}"))?;
    let db = db::Db::open(&acc.db_path())?;
    let root = db
        .meta(sync::ROOT)?
        .context("never synced; run: rust_cloud sync")?;
    let entry = db
        .resolve(&root, rest)?
        .with_context(|| format!("{path}: not found"))?;
    if !entry.is_dir {
        println!("{}", entry.local_name);
        return Ok(());
    }
    let mut kids = db.children(&entry.id)?;
    kids.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then(
            a.local_name
                .to_lowercase()
                .cmp(&b.local_name.to_lowercase()),
        )
    });
    for e in kids {
        let name = if e.is_dir {
            format!("{}/", e.local_name)
        } else {
            e.local_name
        };
        if long {
            let size = e.size.map(human).unwrap_or_else(|| "-".into());
            let date = e
                .mtime
                .as_deref()
                .map(|m| m.get(..16).unwrap_or(m).replace('T', " "))
                .unwrap_or_default();
            println!("{:<9} {:>10}  {:<16}  {}", e.state, size, date, name);
        } else {
            println!("{name}");
        }
    }
    Ok(())
}

fn status() -> Result<()> {
    let accs = Accounts::load()?;
    if accs.list.is_empty() {
        println!("No clouds connected. Run: rust_cloud account add gdrive");
    }
    for a in &accs.list {
        let label = accounts::provider_label(&a.provider).unwrap_or(&a.provider);
        println!(
            "{} ({label}, {})",
            a.name,
            a.email.as_deref().unwrap_or("-")
        );
        println!("  folder: {}", a.mount.display());
        let download = match a.download {
            Download::OnDemand => "when opened",
            Download::All => "everything kept here",
        };
        let delete = match a.delete {
            Delete::Cloud => "in the cloud too",
            Delete::Here => "only frees space here",
        };
        println!("  download: {download}; deleting: {delete}");
        let db = db::Db::open(&a.db_path())?;
        match db.meta(sync::ROOT)? {
            Some(root) => {
                let (dirs, files, bytes) = db.totals(&root)?;
                println!("  {files} files, {dirs} folders, {}", human(bytes));
            }
            None => println!("  never synced"),
        }
        let pending = db.pending_uploads()?;
        if pending > 0 {
            println!("  {pending} changes waiting to be sent");
        }
        if let Some(t) = db
            .meta(sync::LAST_SYNC)?
            .and_then(|t| t.parse::<u64>().ok())
        {
            println!("  last sync: {} s ago", auth::now().saturating_sub(t));
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let Some(cmd) = Cli::parse().cmd else {
        return open_window();
    };
    match cmd {
        Cmd::Account(AccountCmd::Add {
            provider,
            name,
            path,
            folder,
            download,
            delete,
        }) => {
            let o = AddOpts {
                folder,
                download,
                delete,
            };
            if provider == "localdir" {
                add_localdir(name, path, o)
            } else {
                add(&provider, name, o)
            }
        }
        Cmd::Account(AccountCmd::Set {
            account,
            download,
            delete,
            folder,
        }) => set(&account, download, delete, folder),
        Cmd::Setup => open_window(),
        Cmd::Keep { paths } => set_keep(&paths, true),
        Cmd::Free { paths } => set_keep(&paths, false),
        Cmd::Backup(c) => backup_cmd(c),
        Cmd::Account(AccountCmd::List) => {
            for a in Accounts::load()?.list {
                println!(
                    "{}\t{}\t{}\t{}",
                    a.name,
                    a.provider,
                    a.email.unwrap_or_default(),
                    a.mount.display()
                );
            }
            Ok(())
        }
        Cmd::Account(AccountCmd::Remove { account }) => remove(&account),
        Cmd::Sync { account } => {
            let accs = Accounts::load()?;
            let list: Vec<_> = match &account {
                Some(k) => vec![
                    accs.find(k)
                        .cloned()
                        .with_context(|| format!("no account {k}"))?,
                ],
                None => accs.list.clone(),
            };
            if list.is_empty() {
                bail!("no clouds connected; run: rust_cloud account add gdrive");
            }
            let mut failed = false;
            for a in &list {
                if let Err(e) = sync_one(a) {
                    eprintln!("{}: {e:#}", a.name);
                    failed = true;
                }
            }
            if failed {
                std::process::exit(1)
            }
            Ok(())
        }
        Cmd::Watch { interval } => loop {
            for a in &Accounts::load()?.list {
                if let Err(e) = sync_one(a) {
                    eprintln!("{}: {e:#}", a.name);
                }
            }
            std::thread::sleep(Duration::from_secs(interval.max(5)));
        },
        Cmd::Ls { path, long } => ls(path, long),
        Cmd::Status => status(),
        Cmd::Daemon { account, interval } => run_daemon(account, interval),
        Cmd::Service(ServiceCmd::Install) => {
            setup::apply_service()?;
            println!(
                "Service installed and running ({}).",
                desktop::unit_path().display()
            );
            Ok(())
        }
        Cmd::Service(ServiceCmd::Uninstall) => {
            setup::remove_service()?;
            println!("Service removed.");
            Ok(())
        }
    }
}

fn run_daemon(only: Option<String>, interval: u64) -> Result<()> {
    let accs = Accounts::load()?;
    let list: Vec<_> = match &only {
        Some(k) => vec![
            accs.find(k)
                .cloned()
                .with_context(|| format!("no account {k}"))?,
        ],
        None => accs.list.clone(),
    };
    if list.is_empty() {
        bail!("no clouds connected; run: rust_cloud account add gdrive");
    }
    for acc in &list {
        // Baloo only accepts folders that exist.
        let _ = std::fs::create_dir_all(&acc.mount);
        desktop::exclude_from_indexer(&acc.mount);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let mut mounted = Vec::new();
    for acc in &list {
        let result = open_backend(acc).and_then(|b| {
            daemon::mount(acc, b, Duration::from_secs(interval.max(5)), stop.clone())
        });
        match result {
            Ok(m) => {
                let _ = desktop::add_place(acc);
                eprintln!("{}: mounted at {}", acc.name, acc.mount.display());
                mounted.push(m);
            }
            Err(e) => eprintln!("{}: {e:#}", acc.name),
        }
    }
    if mounted.is_empty() {
        bail!("no account could be mounted");
    }
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
    ])?;
    let folders: Vec<_> = list
        .iter()
        .filter(|a| daemon::is_mounted(&a.mount))
        .map(|a| (a.name.clone(), a.mount.clone()))
        .collect();
    std::thread::scope(|sc| {
        sc.spawn(|| tray::run(&mounted, folders, &stop));
        signals.forever().next();
        eprintln!("stopping");
        stop.store(true, Ordering::Relaxed);
    });
    drop(mounted);
    Ok(())
}

/// Asks the folder's service to keep or free items (through an extended
/// attribute, so it works for any path inside a cloud folder).
fn set_keep(paths: &[std::path::PathBuf], keep: bool) -> Result<()> {
    let value: &[u8] = if keep { b"1" } else { b"0" };
    let name = std::ffi::CString::new(fs::XATTR_KEEP)?;
    let state = std::ffi::CString::new(fs::XATTR_STATE)?;
    let mut failed = 0;
    for p in paths {
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes())?;
        // Only items of a cloud folder answer the state attribute.
        // SAFETY: valid C strings; a null buffer of size 0 asks for the length.
        let in_cloud =
            unsafe { libc::getxattr(c.as_ptr(), state.as_ptr(), std::ptr::null_mut(), 0) } > 0;
        if !in_cloud {
            eprintln!("{}: not in a cloud folder", p.display());
            failed += 1;
            continue;
        }
        // SAFETY: valid C strings and a buffer of the given length.
        let r = unsafe {
            libc::setxattr(
                c.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        if r != 0 {
            eprintln!("{}: {}", p.display(), std::io::Error::last_os_error());
            failed += 1;
        }
    }
    if failed > 0 {
        bail!("{failed} of {} failed", paths.len());
    }
    Ok(())
}

#[cfg(feature = "gui")]
fn open_window() -> Result<()> {
    gui::run()
}

#[cfg(not(feature = "gui"))]
fn open_window() -> Result<()> {
    bail!("built without the setup window; see rust_cloud --help")
}

fn backup_cmd(c: BackupCmd) -> Result<()> {
    let accs = Accounts::load()?;
    let mut all = backup::Backups::load()?;
    let abs =
        |p: std::path::PathBuf| -> Result<std::path::PathBuf> { Ok(std::path::absolute(&p)?) };
    let pick = |key: Option<String>| -> Result<String> {
        match key {
            Some(k) => Ok(accs.find(&k).context("no such account")?.id.clone()),
            None if accs.list.len() == 1 => Ok(accs.list[0].id.clone()),
            None => bail!("more than one account: choose one with --account"),
        }
    };
    let changed = match c {
        BackupCmd::List => {
            if all.list.is_empty() {
                println!(
                    "{}",
                    tr("No folders backed up.", "Nenhuma pasta no backup.")
                );
            }
            for b in &all.list {
                let acc = accs
                    .find(&b.account)
                    .map(|a| a.name.as_str())
                    .unwrap_or("?");
                let mode = match b.mode {
                    backup::Mode::Sync => tr("sync", "sincronizar"),
                    backup::Mode::Here => tr("delete only here", "apagar só no PC"),
                };
                println!("{}  →  {acc}  ({mode})", b.path.display());
            }
            false
        }
        BackupCmd::Add {
            path,
            account,
            mode,
        } => {
            all.add(backup::Backup {
                path: abs(path)?,
                account: pick(account)?,
                mode,
                remote: None,
            })?;
            true
        }
        BackupCmd::Set { path, mode } => {
            let path = abs(path)?;
            let mut found = false;
            for b in all.list.iter_mut().filter(|b| b.path == path) {
                b.mode = mode;
                found = true;
            }
            if !found {
                bail!("{} is not backed up", path.display());
            }
            true
        }
        BackupCmd::Remove { path, account } => {
            let path = abs(path)?;
            let acc = account.map(|a| pick(Some(a))).transpose()?;
            let before = all.list.len();
            all.list
                .retain(|b| !(b.path == path && acc.as_ref().is_none_or(|a| *a == b.account)));
            if all.list.len() == before {
                bail!("{} is not backed up", path.display());
            }
            true
        }
        BackupCmd::Redundancy { on } => {
            all.redundancy = on;
            true
        }
    };
    if changed {
        all.save()?;
        if desktop::unit_path().exists() {
            setup::apply_service()?;
        }
    }
    Ok(())
}
