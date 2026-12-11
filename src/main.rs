//! rust_cloud: your clouds as folders on the Linux desktop.

mod accounts;
mod auth;
mod backend;
mod cache;
mod daemon;
mod db;
mod desktop;
mod fs;
mod paths;
mod secrets;
mod sync;

use accounts::{Account, Accounts};
use anyhow::{Context, Result, bail};
use backend::Backend;
use clap::{Parser, Subcommand};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "rust_cloud",
    version,
    about = "Your clouds as folders on the Linux desktop"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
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
    },
    List,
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

fn add_localdir(name: Option<String>, path: Option<std::path::PathBuf>) -> Result<()> {
    let mut accs = Accounts::load()?;
    let path = std::fs::canonicalize(path.context("localdir needs --path FOLDER")?)?;
    let mut acc = accs.new_account("localdir", name.as_deref(), None)?;
    acc.source = Some(path.clone());
    acc.email = Some(path.display().to_string());
    accs.list.push(acc.clone());
    accs.save()?;
    println!("Added \"{}\" ({}).", acc.name, acc.mount.display());
    Ok(())
}

fn add(provider: &str, name: Option<String>) -> Result<()> {
    let mut accs = Accounts::load()?;
    if accounts::provider_label(provider).is_none() {
        let known: Vec<_> = accounts::PROVIDERS.iter().map(|p| p.0).collect();
        bail!("unknown provider {provider}; known: {}", known.join(", "));
    }
    if provider != "gdrive" {
        bail!("{provider} comes in a later stage (through rclone)");
    }
    let cfg = auth::ClientConfig::load()?;
    let tokens = auth::login(&cfg)?;
    let refresh = tokens.refresh_token.clone().unwrap();
    let b = backend::gdrive::GDrive::new(cfg, refresh.clone());
    let info = b.account()?;
    if let Some(existing) = accs
        .list
        .iter()
        .find(|a| a.provider == provider && a.email.as_deref() == Some(info.email.as_str()))
    {
        secrets::store(&existing.secret_key(), &refresh)?;
        println!("{} was already connected; sign-in renewed.", existing.name);
        return Ok(());
    }
    let acc = accs.new_account(provider, name.as_deref(), Some(&info.email))?;
    secrets::store(&acc.secret_key(), &refresh)?;
    accs.list.push(acc.clone());
    accs.save()?;
    println!(
        "Connected {} as \"{}\" ({}).",
        info.email,
        acc.name,
        acc.mount.display()
    );
    let db = db::Db::open(&acc.db_path())?;
    let r = sync::sync(&db, &b)?;
    println!("Listed {} items.", r.items);
    Ok(())
}

fn remove(key: &str) -> Result<()> {
    let mut accs = Accounts::load()?;
    let acc = accs
        .find(key)
        .cloned()
        .with_context(|| format!("no account {key}"))?;
    if let Ok(Some(token)) = secrets::lookup(&acc.secret_key()) {
        let _ = auth::revoke(&token);
    }
    secrets::clear(&acc.secret_key())?;
    if let Some(dir) = acc.db_path().parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
    accs.list.retain(|a| a.id != acc.id);
    accs.save()?;
    let _ = desktop::remove_place(&acc);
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
        let db = db::Db::open(&a.db_path())?;
        match db.meta(sync::ROOT)? {
            Some(root) => {
                let (dirs, files, bytes) = db.totals(&root)?;
                println!("  {files} files, {dirs} folders, {}", human(bytes));
            }
            None => println!("  never synced"),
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
    match Cli::parse().cmd {
        Cmd::Account(AccountCmd::Add {
            provider,
            name,
            path,
        }) => {
            if provider == "localdir" {
                add_localdir(name, path)
            } else {
                add(&provider, name)
            }
        }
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
        Cmd::Service(ServiceCmd::Install) => service_install(),
        Cmd::Service(ServiceCmd::Uninstall) => service_uninstall(),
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
    if let Some(parent) = list[0].mount.parent() {
        // Baloo only accepts folders that exist.
        let _ = std::fs::create_dir_all(parent);
        desktop::exclude_from_indexer(parent);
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
    signals.forever().next();
    eprintln!("stopping");
    stop.store(true, Ordering::Relaxed);
    drop(mounted);
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()?;
    if !status.success() {
        bail!("systemctl --user {} failed", args.join(" "));
    }
    Ok(())
}

fn service_install() -> Result<()> {
    let exe = std::env::current_exe()?;
    let path = desktop::unit_path();
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, desktop::unit_text(&exe))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "rust_cloud.service"])?;
    systemctl(&["restart", "rust_cloud.service"])?;
    println!("Service installed and running ({}).", path.display());
    Ok(())
}

fn service_uninstall() -> Result<()> {
    let path = desktop::unit_path();
    let _ = systemctl(&["disable", "--now", "rust_cloud.service"]);
    let _ = std::fs::remove_file(&path);
    systemctl(&["daemon-reload"])?;
    println!("Service removed.");
    Ok(())
}
