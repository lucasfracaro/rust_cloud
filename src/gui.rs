//! The setup window: connect an account, choose where its folder goes and
//! how it works, and leave the background service running. No terminal.

use crate::accounts::{self, Account, Accounts, Delete, Download};
use crate::setup::{self, SignedIn};
use crate::tr;
use anyhow::Result;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

pub fn run() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("rust_cloud")
            .with_app_id("rust_cloud")
            .with_inner_size([620.0, 560.0])
            .with_min_inner_size([480.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "rust_cloud",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_zoom_factor(1.1);
            Ok(Box::new(App::new()))
        }),
    )
    .map_err(|e| anyhow::anyhow!("opening the window: {e}"))
}

/// What a background job reports back.
enum Done {
    SignedIn(Box<SignedIn>),
    Saved(Account),
    Updated,
    Removed,
    Folder(Option<PathBuf>),
    BackupFolder(Option<PathBuf>),
    BackupsSaved,
    Failed(String),
}

/// Choices for an account, new or connected.
struct Form {
    name: String,
    folder: String,
    /// The folder was typed or picked (not derived from the name).
    folder_set: bool,
    download: Download,
    delete: Delete,
}

impl Form {
    fn of(acc: &Account) -> Self {
        Form {
            name: acc.name.clone(),
            folder: acc.mount.display().to_string(),
            folder_set: true,
            download: acc.download,
            delete: acc.delete,
        }
    }
}

enum Page {
    Home,
    Provider,
    SigningIn,
    New {
        signed: Option<Box<SignedIn>>,
        form: Form,
    },
    Edit {
        acc: Account,
        form: Form,
    },
    Finished(Account),
    Backups(BackupsForm),
}

/// The "Back up PC folders" page.
struct BackupsForm {
    all: crate::backup::Backups,
    /// Account and mode for the next folder added.
    account: String,
    mode: crate::backup::Mode,
    suggested: Vec<PathBuf>,
}

impl BackupsForm {
    fn load(accounts: &[Account]) -> Self {
        BackupsForm {
            all: crate::backup::Backups::load().unwrap_or_default(),
            account: accounts.first().map(|a| a.id.clone()).unwrap_or_default(),
            mode: crate::backup::Mode::Sync,
            suggested: crate::backup::suggested_folders(),
        }
    }
}

fn mode_text(m: crate::backup::Mode) -> &'static str {
    match m {
        crate::backup::Mode::Sync => tr(
            "Sync: deleting on either side deletes on both",
            "Sincronizar: apagar em um lado apaga nos dois",
        ),
        crate::backup::Mode::Here => tr(
            "Delete only on this PC: the cloud keeps a copy",
            "Apagar só no PC: a nuvem guarda uma cópia",
        ),
    }
}

struct App {
    page: Page,
    accounts: Vec<Account>,
    job: Option<Receiver<Done>>,
    /// A job that waits for the folder picker (the page stays usable).
    picker: Option<Receiver<Done>>,
    busy: Option<String>,
    error: Option<String>,
    sign_in_url: Arc<Mutex<Option<String>>>,
    confirm_remove: Option<String>,
}

fn background(ctx: &egui::Context, f: impl FnOnce() -> Done + Send + 'static) -> Receiver<Done> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(f());
        ctx.request_repaint();
    });
    rx
}

fn failed(e: anyhow::Error) -> Done {
    Done::Failed(format!("{e:#}"))
}

fn human(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1000.0 && i + 1 < units.len() {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", units[i])
    }
}

/// The desktop's folder dialog (KDE's through kdialog, else zenity).
fn pick_folder(start: &str, title: &str) -> Option<PathBuf> {
    let tries: [(&str, Vec<&str>); 2] = [
        (
            "kdialog",
            vec!["--getexistingdirectory", start, "--title", title],
        ),
        (
            "zenity",
            vec![
                "--file-selection",
                "--directory",
                "--filename",
                start,
                "--title",
                title,
            ],
        ),
    ];
    for (cmd, args) in tries {
        if let Ok(out) = std::process::Command::new(cmd).args(&args).output() {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (out.status.success() && !path.is_empty()).then(|| PathBuf::from(path));
        }
    }
    None
}

fn open_folder(path: &std::path::Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

fn download_text(d: Download) -> &'static str {
    match d {
        Download::OnDemand => tr(
            "Files are brought when opened",
            "Arquivos baixados ao abrir",
        ),
        Download::All => tr(
            "Everything kept on this computer",
            "Tudo guardado neste computador",
        ),
    }
}

fn delete_text(d: Delete) -> &'static str {
    match d {
        Delete::Cloud => tr(
            "Deleting here deletes in the cloud",
            "Apagar aqui apaga na nuvem",
        ),
        Delete::Here => tr(
            "Deleting here only frees space",
            "Apagar aqui só libera espaço",
        ),
    }
}

impl App {
    fn new() -> Self {
        let accounts = Accounts::load().map(|a| a.list).unwrap_or_default();
        let page = if accounts.is_empty() {
            Page::Provider
        } else {
            Page::Home
        };
        App {
            page,
            accounts,
            job: None,
            picker: None,
            busy: None,
            error: None,
            sign_in_url: Arc::new(Mutex::new(None)),
            confirm_remove: None,
        }
    }

    fn reload(&mut self) {
        self.accounts = Accounts::load().map(|a| a.list).unwrap_or_default();
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        text: &str,
        f: impl FnOnce() -> Done + Send + 'static,
    ) {
        self.error = None;
        self.busy = Some(text.to_string());
        self.job = Some(background(ctx, f));
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.picker
            && let Ok(Done::BackupFolder(path)) = rx.try_recv()
        {
            self.picker = None;
            if let Some(p) = path
                && let Page::Backups(f) = &mut self.page
            {
                let b = crate::backup::Backup {
                    path: p,
                    account: f.account.clone(),
                    mode: f.mode,
                    remote: None,
                };
                match f.all.add(b) {
                    Ok(()) => self.save_backups(),
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
            }
        }
        if let Some(rx) = &self.picker
            && let Ok(Done::Folder(path)) = rx.try_recv()
        {
            self.picker = None;
            if let Some(p) = path
                && let Page::New { form, .. } | Page::Edit { form, .. } = &mut self.page
            {
                // An existing folder with files: the account gets its own
                // folder inside it.
                let has_files = std::fs::read_dir(&p).is_ok_and(|mut r| r.next().is_some());
                let p = if has_files && !crate::daemon::is_mounted(&p) {
                    p.join(&form.name)
                } else {
                    p
                };
                form.folder = p.display().to_string();
                form.folder_set = true;
            }
        }
        let Some(rx) = &self.job else {
            return;
        };
        let Ok(done) = rx.try_recv() else {
            return;
        };
        self.job = None;
        self.busy = None;
        match done {
            Done::SignedIn(signed) => {
                let existing = setup::existing("gdrive", &signed.email).ok().flatten();
                let form = match &existing {
                    Some(acc) => Form::of(acc),
                    None => {
                        let accs = Accounts::load().unwrap_or_default();
                        let draft = accs.new_account("gdrive", None, Some(&signed.email));
                        let (name, folder) = draft
                            .map(|d| (d.name, d.mount.display().to_string()))
                            .unwrap_or_default();
                        Form {
                            name,
                            folder,
                            folder_set: false,
                            download: Download::OnDemand,
                            delete: Delete::Cloud,
                        }
                    }
                };
                self.page = Page::New {
                    signed: Some(signed),
                    form,
                };
            }
            Done::Saved(acc) => {
                self.reload();
                self.page = Page::Finished(acc);
            }
            Done::Updated | Done::Removed => {
                self.reload();
                self.page = if self.accounts.is_empty() {
                    Page::Provider
                } else {
                    Page::Home
                };
            }
            Done::Folder(_) | Done::BackupFolder(_) => {}
            Done::BackupsSaved => {
                if let Page::Backups(f) = &mut self.page {
                    // the service wrote the cloud folder ids
                    f.all = crate::backup::Backups::load().unwrap_or_default();
                }
            }
            Done::Failed(e) => {
                self.error = Some(e);
                if matches!(self.page, Page::SigningIn) {
                    self.page = Page::Provider;
                }
            }
        }
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr("Your clouds", "Suas nuvens"));
        ui.add_space(8.0);
        let mut action: Option<(usize, &str)> = None;
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - 60.0)
            .show(ui, |ui| {
                for (i, acc) in self.accounts.iter().enumerate() {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let label =
                            accounts::provider_label(&acc.provider).unwrap_or(&acc.provider);
                        ui.label(egui::RichText::new(&acc.name).strong().size(16.0));
                        ui.label(format!("{label} · {}", acc.email.as_deref().unwrap_or("-")));
                        ui.label(acc.mount.display().to_string());
                        ui.label(format!(
                            "{} · {}",
                            download_text(acc.download),
                            delete_text(acc.delete)
                        ));
                        ui.horizontal(|ui| {
                            if ui.button(tr("Open folder", "Abrir pasta")).clicked() {
                                action = Some((i, "open"));
                            }
                            if ui.button(tr("Change", "Alterar")).clicked() {
                                action = Some((i, "edit"));
                            }
                            if self.confirm_remove.as_deref() == Some(acc.id.as_str()) {
                                ui.label(tr(
                                    "Disconnect? Files stay in the cloud.",
                                    "Desconectar? Os arquivos continuam na nuvem.",
                                ));
                                if ui
                                    .button(tr("Yes, disconnect", "Sim, desconectar"))
                                    .clicked()
                                {
                                    action = Some((i, "remove"));
                                }
                                if ui.button(tr("No", "Não")).clicked() {
                                    action = Some((i, "keep"));
                                }
                            } else if ui.button(tr("Disconnect", "Desconectar")).clicked() {
                                action = Some((i, "ask"));
                            }
                        });
                    });
                    ui.add_space(6.0);
                }
            });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .button(
                    egui::RichText::new(tr("+ Connect another account", "+ Conectar outra conta"))
                        .size(15.0),
                )
                .clicked()
            {
                self.page = Page::Provider;
            }
            if ui
                .button(
                    egui::RichText::new(tr("Back up PC folders…", "Backup de pastas do PC…"))
                        .size(15.0),
                )
                .clicked()
            {
                self.error = None;
                self.page = Page::Backups(BackupsForm::load(&self.accounts));
            }
        });
        let Some((i, what)) = action else {
            return;
        };
        let acc = self.accounts[i].clone();
        match what {
            "open" => open_folder(&acc.mount),
            "edit" => {
                self.page = Page::Edit {
                    form: Form::of(&acc),
                    acc,
                }
            }
            "ask" => self.confirm_remove = Some(acc.id),
            "keep" => self.confirm_remove = None,
            "remove" => {
                self.confirm_remove = None;
                let ctx = ui.ctx().clone();
                self.start(
                    &ctx,
                    tr("Disconnecting…", "Desconectando…"),
                    move || match setup::remove(&acc).and_then(|()| setup::apply_service()) {
                        Ok(()) => Done::Removed,
                        Err(e) => failed(e),
                    },
                );
            }
            _ => {}
        }
    }

    fn provider(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr("Connect a cloud", "Conectar uma nuvem"));
        ui.add_space(4.0);
        ui.label(tr(
            "Its files show up in a folder of yours, also in Dolphin's side panel.",
            "Os arquivos aparecem numa pasta sua, também no painel lateral do Dolphin.",
        ));
        ui.add_space(12.0);
        let big = |t: &str| {
            egui::Button::new(egui::RichText::new(t).size(16.0)).min_size(egui::vec2(260.0, 40.0))
        };
        if ui.add(big("Google Drive")).clicked() {
            *self.sign_in_url.lock().unwrap() = None;
            let url = self.sign_in_url.clone();
            let ctx = ui.ctx().clone();
            let repaint = ctx.clone();
            self.page = Page::SigningIn;
            self.start(&ctx, "", move || {
                match setup::sign_in_google(move |u| {
                    *url.lock().unwrap() = Some(u.to_string());
                    repaint.request_repaint();
                }) {
                    Ok(s) => Done::SignedIn(Box::new(s)),
                    Err(e) => failed(e),
                }
            });
        }
        ui.add_space(6.0);
        for (_, label, native) in accounts::PROVIDERS {
            if !native {
                ui.add_enabled(
                    false,
                    big(&format!("{label} ({})", tr("coming soon", "em breve"))),
                );
                ui.add_space(6.0);
            }
        }
        if !self.accounts.is_empty() {
            ui.add_space(12.0);
            if ui.button(tr("← Back", "← Voltar")).clicked() {
                self.page = Page::Home;
            }
        }
    }

    fn signing_in(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr("Sign in to Google", "Entre na sua conta do Google"));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(tr(
                "Finish in the browser window that opened: sign in and allow access.",
                "Termine na janela do navegador que abriu: entre na conta e permita o acesso.",
            ));
        });
        if let Some(url) = self.sign_in_url.lock().unwrap().clone() {
            ui.add_space(12.0);
            ui.label(tr("The browser did not open?", "O navegador não abriu?"));
            ui.horizontal(|ui| {
                if ui.button(tr("Open again", "Abrir de novo")).clicked() {
                    let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
                }
                if ui
                    .button(tr("Copy the address", "Copiar o endereço"))
                    .clicked()
                {
                    ui.ctx().copy_text(url.clone());
                }
            });
        }
    }

    /// Name, folder and the two modes (shared by new and connected accounts).
    fn form(&mut self, ui: &mut egui::Ui, used: Option<u64>) {
        let picker_open = self.picker.is_some();
        let (Page::New { form, .. } | Page::Edit { form, .. }) = &mut self.page else {
            return;
        };
        let editing_name = ui.horizontal(|ui| {
            ui.label(tr("Name:", "Nome:"));
            ui.add(egui::TextEdit::singleline(&mut form.name).desired_width(300.0))
                .changed()
        });
        if editing_name.inner && !form.folder_set {
            form.folder = accounts::clouds_dir()
                .join(&form.name)
                .display()
                .to_string();
        }
        ui.add_space(10.0);
        ui.label(egui::RichText::new(tr("Folder", "Pasta")).strong());
        let mut pick = false;
        ui.horizontal(|ui| {
            if ui
                .add(egui::TextEdit::singleline(&mut form.folder).desired_width(380.0))
                .changed()
            {
                form.folder_set = true;
            }
            pick = ui
                .add_enabled(!picker_open, egui::Button::new(tr("Browse…", "Procurar…")))
                .clicked();
        });
        let folder = PathBuf::from(form.folder.trim());
        let skip = match &self.page {
            Page::Edit { acc, .. } => Some(acc.id.clone()),
            _ => None,
        };
        let (Page::New { form, .. } | Page::Edit { form, .. }) = &mut self.page else {
            return;
        };
        if let Some(p) = setup::folder_problem(&folder, skip.as_deref()) {
            ui.colored_label(ui.visuals().error_fg_color, p);
        }
        if pick {
            let start = folder
                .ancestors()
                .find(|p| p.is_dir())
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            self.picker = Some(background(ui.ctx(), move || {
                Done::Folder(pick_folder(
                    &start,
                    tr("Folder for the files", "Pasta para os arquivos"),
                ))
            }));
            return;
        }

        ui.add_space(12.0);
        ui.label(egui::RichText::new(tr("Downloads", "Downloads")).strong());
        ui.radio_value(
            &mut form.download,
            Download::OnDemand,
            tr(
                "On demand: everything shows up, and a file is downloaded when you open it",
                "Sob demanda: tudo aparece, e o arquivo é baixado quando você abre",
            ),
        );
        ui.radio_value(
            &mut form.download,
            Download::All,
            tr(
                "Download everything: keep all files on this computer (works offline)",
                "Baixar tudo: guarda todos os arquivos neste computador (funciona sem internet)",
            ),
        );
        let free = setup::free_space(&folder);
        if let (Some(used), Some(free)) = (used, free) {
            let text = format!(
                "{} {} · {} {}",
                tr("In the cloud:", "Na nuvem:"),
                human(used),
                tr("free on this disk:", "livre neste disco:"),
                human(free)
            );
            if form.download == Download::All && used > free {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("{text} — {}", tr("does not fit", "não cabe")),
                );
            } else {
                ui.weak(text);
            }
        }

        ui.add_space(12.0);
        ui.label(egui::RichText::new(tr("Deleting", "Ao apagar")).strong());
        ui.radio_value(
            &mut form.delete,
            Delete::Cloud,
            tr(
                "Delete in the cloud too (it goes to the cloud's trash)",
                "Apagar na nuvem também (vai para a lixeira da nuvem)",
            ),
        );
        ui.radio_value(
            &mut form.delete,
            Delete::Here,
            tr(
                "Delete only on this computer: frees the space, the file stays in the cloud and in the folder as \"online only\"",
                "Apagar só neste computador: libera o espaço, o arquivo continua na nuvem e na pasta como \"só online\"",
            ),
        );
        ui.weak(tr(
            "A file that was not downloaded only exists in the cloud: deleting it in \"delete in the cloud\" mode deletes it there.",
            "Um arquivo que não foi baixado só existe na nuvem: apagar no modo \"apagar na nuvem\" apaga ele lá.",
        ));
    }

    fn new_account(&mut self, ui: &mut egui::Ui) {
        let Page::New { signed, .. } = &self.page else {
            return;
        };
        let (email, used) = signed
            .as_ref()
            .map(|s| (s.email.clone(), s.used_bytes))
            .unwrap_or_default();
        ui.heading(tr("Almost there", "Quase lá"));
        ui.label(format!("{} {email}", tr("Signed in as", "Conectado como")));
        ui.add_space(10.0);
        self.form(ui, used);
        ui.add_space(16.0);
        let Page::New { signed, form } = &mut self.page else {
            return;
        };
        let folder = PathBuf::from(form.folder.trim());
        let ok = !form.name.trim().is_empty()
            && setup::folder_problem(&folder, None).is_none()
            && signed.is_some();
        let (finish, cancel) = ui
            .horizontal(|ui| {
                let finish = ui
                    .add_enabled(
                        ok,
                        egui::Button::new(egui::RichText::new(tr("Finish", "Concluir")).size(15.0)),
                    )
                    .clicked();
                (finish, ui.button(tr("Cancel", "Cancelar")).clicked())
            })
            .inner;
        if finish {
            let s = signed.take().unwrap();
            let (name, download, delete) =
                (form.name.trim().to_string(), form.download, form.delete);
            let ctx = ui.ctx().clone();
            self.start(
                &ctx,
                tr(
                    "Listing your files and starting the service…",
                    "Listando seus arquivos e iniciando o serviço…",
                ),
                move || {
                    let r =
                        setup::save_google(*s, &name, folder, download, delete).and_then(|acc| {
                            setup::apply_service()?;
                            setup::wait_mounted(&acc, 20);
                            Ok(acc)
                        });
                    match r {
                        Ok(acc) => Done::Saved(acc),
                        Err(e) => failed(e),
                    }
                },
            );
        } else if cancel {
            self.page = if self.accounts.is_empty() {
                Page::Provider
            } else {
                Page::Home
            };
        }
    }

    fn edit(&mut self, ui: &mut egui::Ui) {
        let Page::Edit { acc, .. } = &self.page else {
            return;
        };
        ui.heading(&acc.name);
        ui.label(acc.email.clone().unwrap_or_default());
        ui.add_space(10.0);
        self.form(ui, None);
        ui.add_space(16.0);
        let Page::Edit { acc, form } = &mut self.page else {
            return;
        };
        let folder = PathBuf::from(form.folder.trim());
        let ok =
            !form.name.trim().is_empty() && setup::folder_problem(&folder, Some(&acc.id)).is_none();
        let (save, cancel) = ui
            .horizontal(|ui| {
                let save = ui
                    .add_enabled(ok, egui::Button::new(tr("Save", "Salvar")))
                    .clicked();
                (save, ui.button(tr("Cancel", "Cancelar")).clicked())
            })
            .inner;
        if save {
            let mut acc = acc.clone();
            acc.name = form.name.trim().to_string();
            acc.download = form.download;
            acc.delete = form.delete;
            acc.mount = folder;
            let ctx = ui.ctx().clone();
            self.start(
                &ctx,
                tr(
                    "Saving and restarting the service…",
                    "Salvando e reiniciando o serviço…",
                ),
                move || match setup::update(&acc).and_then(|()| setup::apply_service()) {
                    Ok(()) => Done::Updated,
                    Err(e) => failed(e),
                },
            );
        } else if cancel {
            self.page = Page::Home;
        }
    }

    fn finished(&mut self, ui: &mut egui::Ui) {
        let Page::Finished(acc) = &self.page else {
            return;
        };
        let acc = acc.clone();
        ui.heading(tr("Ready", "Pronto"));
        ui.add_space(6.0);
        ui.label(format!(
            "{} {}",
            tr("Your files are in", "Seus arquivos estão em"),
            acc.mount.display()
        ));
        ui.label(tr(
            "The folder is also in Dolphin's side panel, and comes back by itself when you log in.",
            "A pasta também está no painel lateral do Dolphin e volta sozinha quando você entra no sistema.",
        ));
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            if ui
                .button(egui::RichText::new(tr("Open folder", "Abrir pasta")).size(15.0))
                .clicked()
            {
                open_folder(&acc.mount);
            }
            if ui.button(tr("Done", "Concluir")).clicked() {
                self.page = Page::Home;
            }
        });
    }
}

impl App {
    /// Saves backups.toml and restarts the service so it picks the change up.
    fn save_backups(&mut self) {
        let Page::Backups(f) = &self.page else {
            return;
        };
        if let Err(e) = f.all.save() {
            self.error = Some(format!("{e:#}"));
            return;
        }
        self.error = None;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(match setup::apply_service() {
                Ok(()) => Done::BackupsSaved,
                Err(e) => failed(e),
            });
        });
        // the page stays usable while the service restarts
        self.job = Some(rx);
    }

    fn backups(&mut self, ui: &mut egui::Ui) {
        let Page::Backups(f) = &mut self.page else {
            return;
        };
        let accounts = &self.accounts;
        let name_of = |id: &str| {
            accounts
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| "?".into())
        };
        ui.heading(tr("Back up PC folders", "Backup de pastas do PC"));
        ui.label(tr(
            "Each folder is copied to Computers / this PC in the chosen cloud and kept up to date.",
            "Cada pasta é copiada para Computadores / este PC na nuvem escolhida e fica sempre atualizada.",
        ));
        ui.add_space(8.0);
        let mut changed = false;
        let mut remove: Option<usize> = None;
        let mut pick = false;
        let mut add: Option<PathBuf> = None;
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - 40.0)
            .show(ui, |ui| {
                if f.all.list.is_empty() {
                    ui.label(tr("No folders yet.", "Nenhuma pasta ainda."));
                }
                for (i, b) in f.all.list.iter_mut().enumerate() {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(egui::RichText::new(b.path.display().to_string()).strong());
                        ui.label(format!(
                            "{} {}",
                            tr("Goes to:", "Vai para:"),
                            name_of(&b.account)
                        ));
                        for m in [crate::backup::Mode::Sync, crate::backup::Mode::Here] {
                            changed |= ui.radio_value(&mut b.mode, m, mode_text(m)).changed();
                        }
                        ui.horizontal(|ui| {
                            if ui.button(tr("Open", "Abrir")).clicked() {
                                open_folder(&b.path);
                            }
                            if ui
                                .button(tr("Stop backing up", "Parar o backup"))
                                .on_hover_text(tr(
                                    "Nothing is deleted, here or in the cloud.",
                                    "Nada é apagado, nem aqui nem na nuvem.",
                                ))
                                .clicked()
                            {
                                remove = Some(i);
                            }
                        });
                    });
                    ui.add_space(4.0);
                }
                ui.add_space(8.0);
                ui.label(egui::RichText::new(tr("Add a folder", "Adicionar uma pasta")).strong());
                if accounts.len() > 1 {
                    egui::ComboBox::from_label(tr("Cloud", "Nuvem"))
                        .selected_text(name_of(&f.account))
                        .show_ui(ui, |ui| {
                            for a in accounts {
                                ui.selectable_value(&mut f.account, a.id.clone(), &a.name);
                            }
                        });
                }
                for m in [crate::backup::Mode::Sync, crate::backup::Mode::Here] {
                    ui.radio_value(&mut f.mode, m, mode_text(m));
                }
                ui.horizontal_wrapped(|ui| {
                    for p in &f.suggested {
                        if f.all.list.iter().any(|b| &b.path == p) {
                            continue;
                        }
                        let label = p.file_name().unwrap_or_default().to_string_lossy();
                        if ui.button(format!("+ {label}")).clicked() {
                            add = Some(p.clone());
                        }
                    }
                    if ui.button(tr("Other folder…", "Outra pasta…")).clicked() {
                        pick = true;
                    }
                });
                ui.add_space(8.0);
                changed |= ui
                    .checkbox(
                        &mut f.all.redundancy,
                        tr(
                            "Allow the same folder in more than one cloud",
                            "Permitir a mesma pasta em mais de uma nuvem",
                        ),
                    )
                    .on_hover_text(tr(
                        "Costs little processing; it uses more internet and cloud space.",
                        "Gasta pouco processamento; usa mais internet e espaço na nuvem.",
                    ))
                    .changed();
            });
        if let Some(i) = remove {
            f.all.list.remove(i);
            changed = true;
        }
        if let Some(p) = add {
            let b = crate::backup::Backup {
                path: p,
                account: f.account.clone(),
                mode: f.mode,
                remote: None,
            };
            match f.all.add(b) {
                Ok(()) => changed = true,
                Err(e) => self.error = Some(format!("{e:#}")),
            }
        }
        if pick && self.picker.is_none() {
            let home = std::env::var("HOME").unwrap_or_default();
            self.picker = Some(background(ui.ctx(), move || {
                Done::BackupFolder(pick_folder(
                    &home,
                    tr("Folder to back up", "Pasta para o backup"),
                ))
            }));
        }
        if changed {
            self.save_backups();
        }
        if ui.button(tr("Back", "Voltar")).clicked() {
            self.error = None;
            self.page = Page::Home;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(text) = self.busy.clone()
                && !matches!(self.page, Page::SigningIn)
            {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.spinner();
                    ui.label(text);
                });
                return;
            }
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
                ui.add_space(6.0);
            }
            match self.page {
                Page::Home => self.home(ui),
                Page::Provider => self.provider(ui),
                Page::SigningIn => self.signing_in(ui),
                Page::New { .. } => self.new_account(ui),
                Page::Edit { .. } => self.edit(ui),
                Page::Finished(_) => self.finished(ui),
                Page::Backups(_) => self.backups(ui),
            }
        });
    }
}
