//! The tray icon: how syncing goes, pause, open the folders, settings.

use crate::daemon::{Mounted, PAUSED};
use crate::tr;
use ksni::blocking::TrayMethods;
use ksni::menu::StandardItem;
use ksni::{MenuItem, ToolTip, Tray};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Clone, Default, PartialEq)]
struct Summary {
    pending: u64,
    failing: u64,
    offline: bool,
    paused: bool,
}

struct CloudTray {
    folders: Vec<(String, PathBuf)>,
    now: Summary,
}

fn summary(mounts: &[Mounted]) -> Summary {
    let mut s = Summary {
        paused: PAUSED.load(Ordering::Relaxed),
        ..Default::default()
    };
    for m in mounts {
        let (p, f) = m.shared.upload_summary();
        s.pending += p;
        s.failing += f;
        s.offline |= !m.online.load(Ordering::Relaxed);
    }
    s
}

fn spawn(cmd: &mut std::process::Command) {
    if let Ok(mut c) = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || c.wait());
    }
}

fn open_settings() {
    if let Ok(exe) = std::env::current_exe() {
        spawn(std::process::Command::new(exe).arg("setup"));
    }
}

fn item(label: String, f: impl Fn(&mut CloudTray) + Send + Sync + 'static) -> MenuItem<CloudTray> {
    StandardItem {
        label,
        activate: Box::new(f),
        ..Default::default()
    }
    .into()
}

impl CloudTray {
    fn status_text(&self) -> String {
        let s = &self.now;
        if s.paused {
            tr("Syncing paused", "Sincronização pausada").into()
        } else if s.failing > 0 {
            format!(
                "{} {}",
                s.failing,
                tr(
                    "files could not be sent",
                    "arquivos não puderam ser enviados"
                )
            )
        } else if s.offline {
            tr(
                "No connection: changes wait here",
                "Sem conexão: as mudanças esperam aqui",
            )
            .into()
        } else if s.pending > 0 {
            format!("{} {}", tr("Sending", "Enviando"), s.pending)
        } else {
            tr("Everything is synced", "Tudo sincronizado").into()
        }
    }
}

impl Tray for CloudTray {
    fn id(&self) -> String {
        "rust_cloud".into()
    }
    fn title(&self) -> String {
        "rust_cloud".into()
    }
    fn icon_name(&self) -> String {
        "folder-cloud".into()
    }
    fn overlay_icon_name(&self) -> String {
        let s = &self.now;
        if s.paused {
            "state-pause"
        } else if s.failing > 0 {
            "state-error"
        } else if s.offline {
            "state-offline"
        } else if s.pending > 0 {
            "state-sync"
        } else {
            ""
        }
        .into()
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "rust_cloud".into(),
            description: self.status_text(),
            ..Default::default()
        }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        if let Some((_, path)) = self.folders.first() {
            spawn(std::process::Command::new("xdg-open").arg(path));
        }
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut menu = vec![
            StandardItem {
                label: self.status_text(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];
        for (name, path) in &self.folders {
            let path = path.clone();
            menu.push(item(format!("{} {name}", tr("Open", "Abrir")), move |_| {
                spawn(std::process::Command::new("xdg-open").arg(&path))
            }));
        }
        menu.push(MenuItem::Separator);
        let label = if self.now.paused {
            tr("Resume syncing", "Retomar sincronização")
        } else {
            tr("Pause syncing", "Pausar sincronização")
        };
        menu.push(item(label.into(), |t| {
            let paused = !PAUSED.load(Ordering::Relaxed);
            PAUSED.store(paused, Ordering::Relaxed);
            t.now.paused = paused;
        }));
        menu.push(item(tr("Settings…", "Configurações…").into(), |_| {
            open_settings()
        }));
        menu
    }
}

/// Shows the icon and keeps it up to date until `stop`. Returns at once when
/// the desktop has no tray.
pub fn run(
    mounts: &[Mounted],
    folders: Vec<(String, PathBuf)>,
    stop: &std::sync::atomic::AtomicBool,
) {
    // Test runs (RUST_CLOUD_HOME) stay off the real desktop.
    if std::env::var_os("RUST_CLOUD_HOME").is_some()
        && std::env::var_os("RUST_CLOUD_TRAY").is_none()
    {
        return;
    }
    let now = summary(mounts);
    let handle = match (CloudTray { folders, now }).spawn() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("no tray icon: {e}");
            return;
        }
    };
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(2));
        let s = summary(mounts);
        if handle
            .update(|t| {
                if t.now != s {
                    t.now = s.clone();
                }
            })
            .is_none()
        {
            return;
        }
    }
}
