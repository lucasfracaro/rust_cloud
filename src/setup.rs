//! Connecting an account and keeping the background service in step: shared
//! by the command line and the setup window.

use crate::accounts::{Account, Accounts, Delete, Download};
use crate::backend::{Backend, gdrive::GDrive};
use crate::{auth, db, desktop, secrets, sync};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// A signed-in Google account, before it is saved.
pub struct SignedIn {
    pub email: String,
    pub used_bytes: Option<u64>,
    refresh: String,
    cfg: auth::ClientConfig,
}

/// Opens the browser to sign in to Google; `show` gets the address too.
pub fn sign_in_google(show: impl FnOnce(&str)) -> Result<SignedIn> {
    let cfg = auth::ClientConfig::load()?;
    let tokens = auth::login_with(&cfg, show)?;
    let refresh = tokens
        .refresh_token
        .context("Google did not send a refresh token")?;
    let info = GDrive::new(cfg.clone(), refresh.clone()).account()?;
    Ok(SignedIn {
        email: info.email,
        used_bytes: info.used_bytes,
        refresh,
        cfg,
    })
}

/// The account already connected with this e-mail, if any.
pub fn existing(provider: &str, email: &str) -> Result<Option<Account>> {
    Ok(Accounts::load()?
        .list
        .into_iter()
        .find(|a| a.provider == provider && a.email.as_deref() == Some(email)))
}

/// Why a folder cannot hold an account, if it cannot.
pub fn folder_problem(path: &Path, skip_account: Option<&str>) -> Option<String> {
    if !path.is_absolute() {
        return Some(
            crate::tr(
                "Use a full path, starting with /.",
                "Use o caminho completo, começando com /.",
            )
            .into(),
        );
    }
    if let Ok(accs) = Accounts::load()
        && let Some(a) = accs
            .list
            .iter()
            .find(|a| a.mount == path && Some(a.id.as_str()) != skip_account)
    {
        return Some(format!(
            "{} {}",
            crate::tr("Already used by", "Já usada por"),
            a.name
        ));
    }
    if crate::daemon::is_mounted(path) {
        return None;
    }
    match std::fs::read_dir(path).map(|mut rd| rd.next().is_some()) {
        Ok(true) => Some(
            crate::tr(
                "The folder must be empty (or not exist yet).",
                "A pasta precisa estar vazia (ou ainda não existir).",
            )
            .into(),
        ),
        _ => None,
    }
}

/// Free space where `path` (or its nearest existing parent) lives.
pub fn free_space(path: &Path) -> Option<u64> {
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a valid out pointer.
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0)
        .then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

/// Saves a signed-in Google account and lists its files once.
pub fn save_google(
    signed: SignedIn,
    name: &str,
    mount: PathBuf,
    download: Download,
    delete: Delete,
) -> Result<Account> {
    let mut accs = Accounts::load()?;
    if let Some(mut acc) = accs
        .list
        .iter()
        .find(|a| a.provider == "gdrive" && a.email.as_deref() == Some(signed.email.as_str()))
        .cloned()
    {
        // Already connected: renew the sign-in and take the new choices.
        secrets::store(&acc.secret_key(), &signed.refresh)?;
        acc.download = download;
        acc.delete = delete;
        update(&acc)?;
        return Ok(acc);
    }
    let mut acc = accs.new_account("gdrive", Some(name), Some(&signed.email))?;
    if let Some(p) = folder_problem(&mount, None) {
        bail!("{p}");
    }
    acc.mount = mount;
    acc.download = download;
    acc.delete = delete;
    secrets::store(&acc.secret_key(), &signed.refresh)?;
    accs.list.push(acc.clone());
    accs.save()?;
    let b = GDrive::new(signed.cfg, signed.refresh);
    let db = db::Db::open(&acc.db_path())?;
    sync::sync(&db, &b as &dyn Backend)?;
    Ok(acc)
}

/// Saves changed choices of an account.
pub fn update(acc: &Account) -> Result<()> {
    let mut accs = Accounts::load()?;
    if acc.name.trim().is_empty() || acc.name.contains('/') || acc.name.starts_with('.') {
        bail!("{}", crate::tr("Invalid name", "Nome inválido"));
    }
    if accs
        .list
        .iter()
        .any(|a| a.id != acc.id && a.name == acc.name)
    {
        bail!(
            "{} {}",
            crate::tr(
                "There is already an account named",
                "Já existe uma conta chamada"
            ),
            acc.name
        );
    }
    let slot = accs
        .list
        .iter_mut()
        .find(|a| a.id == acc.id)
        .with_context(|| format!("no account {}", acc.name))?;
    if slot.mount != acc.mount
        && let Some(p) = folder_problem(&acc.mount, Some(&acc.id))
    {
        bail!("{p}");
    }
    // The side-panel entry is added again, with the new name or folder, when
    // the service mounts it.
    let replaced = slot.mount != acc.mount || slot.name != acc.name;
    let old = std::mem::replace(slot, acc.clone());
    accs.save()?;
    if replaced {
        let _ = desktop::remove_place(&old);
    }
    Ok(())
}

/// Disconnects an account and deletes what it kept on this computer.
pub fn remove(acc: &Account) -> Result<()> {
    let mut accs = Accounts::load()?;
    if let Ok(Some(token)) = secrets::lookup(&acc.secret_key()) {
        let _ = auth::revoke(&token);
    }
    secrets::clear(&acc.secret_key())?;
    if let Some(dir) = acc.db_path().parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
    accs.list.retain(|a| a.id != acc.id);
    accs.save()?;
    let _ = desktop::remove_place(acc);
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<()> {
    let out = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .context("running systemctl")?;
    if !out.status.success() {
        bail!(
            "systemctl --user {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Installs the background service (starts with the session) and restarts
/// it so it picks up the accounts as they are now. With no accounts left it
/// is turned off instead.
/// A test home (`RUST_CLOUD_HOME`) never touches the real service.
fn test_home() -> bool {
    std::env::var_os("RUST_CLOUD_HOME").is_some()
}

pub fn apply_service() -> Result<()> {
    if test_home() {
        return Ok(());
    }
    let path = desktop::unit_path();
    if Accounts::load()?.list.is_empty() {
        let _ = systemctl(&["disable", "--now", "rust_cloud.service"]);
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let text = desktop::unit_text(&exe);
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, text)?;
        systemctl(&["daemon-reload"])?;
    }
    systemctl(&["enable", "rust_cloud.service"])?;
    systemctl(&["restart", "rust_cloud.service"])?;
    Ok(())
}

pub fn remove_service() -> Result<()> {
    if test_home() {
        return Ok(());
    }
    let path = desktop::unit_path();
    let _ = systemctl(&["disable", "--now", "rust_cloud.service"]);
    let _ = std::fs::remove_file(&path);
    systemctl(&["daemon-reload"])
}

/// Waits (up to `secs`) for the account's folder to be mounted.
pub fn wait_mounted(acc: &Account, secs: u64) -> bool {
    for _ in 0..secs * 10 {
        if crate::daemon::is_mounted(&acc.mount) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}
