//! egui GUI for unrust.
//!
//! Background work runs on plain threads reporting back through an
//! `mpsc` channel; the UI polls the channel each frame and asks for a
//! repaint every 120 ms while busy. All destructive actions go through a
//! confirmation modal and then run on a worker thread that logs progress.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use unrust_core::{
    fuzzy_score, DateVal, Group, Hive, InstalledApp, LeftoverItem, RegView, RegistryLocation,
    Source,
};
use unrust_startup::StartupItem;
use unrust_tracker::{Snapshot, TrackedChange, TrackedKind};
use unrust_uninstall::UninstallMode;
use unrust_updater::UpdateInfo;

use crate::settings::Settings;

const ROW_HEIGHT: f32 = 34.0;

/// Messages from background threads to the UI thread.
enum Msg {
    AppsLoaded(Vec<InstalledApp>),
    StoreLoaded(Vec<InstalledApp>),
    StartupLoaded(Vec<StartupItem>),
    ScanDone(String, Vec<LeftoverItem>),
    OpLog(String),
    UpdateFound(Option<UpdateInfo>),
    TrackerSnapDone(Box<Snapshot>),
    TrackerDiffDone(Vec<TrackedChange>),
    ReloadApps,
    ReloadStore,
    ReloadStartup,
    CloseApp,
    Busy(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Programs,
    Store,
    Startup,
    Tracker,
}

/// A pending destructive action waiting for confirmation.
#[derive(Clone)]
struct ConfirmRequest {
    title: String,
    body: String,
    note: String,
    action: ConfirmAction,
}

#[derive(Clone)]
enum ConfirmAction {
    Uninstall {
        apps: Vec<InstalledApp>,
        mode: UninstallMode,
    },
    ForceRemove {
        app: InstalledApp,
        items: Vec<LeftoverItem>,
    },
    StoreRemove {
        app: InstalledApp,
    },
    StartupRemove {
        item: StartupItem,
    },
    TrackerDelete {
        changes: Vec<TrackedChange>,
    },
}

/// Entry point: clean up a stale `<exe>.old.exe`, then run the eframe app.
pub fn run() {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 760.0])
            .with_title("unrust"),
        ..Default::default()
    };
    let _ = eframe::run_native(
        "unrust",
        options,
        Box::new(|cc| Ok(Box::new(UnrustApp::new(cc)))),
    );
}

#[allow(clippy::struct_excessive_bools)]
struct UnrustApp {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    settings: Settings,
    elevated: bool,
    search: String,
    search_focus_pending: bool,
    group: Group,
    tab: Tab,
    apps: Vec<InstalledApp>,
    apps_loaded: bool,
    apps_loading: bool,
    store_apps: Vec<InstalledApp>,
    store_loaded: bool,
    store_loading: bool,
    startup_items: Vec<StartupItem>,
    startup_loaded: bool,
    startup_loading: bool,
    selected_id: Option<String>,
    checked: HashSet<String>,
    leftovers: Vec<LeftoverItem>,
    leftover_app_id: Option<String>,
    leftover_checked: HashSet<PathBuf>,
    tracker_before: Option<Snapshot>,
    tracker_changes: Vec<TrackedChange>,
    tracker_checked: HashSet<PathBuf>,
    log_lines: Vec<String>,
    busy: bool,
    confirm: Option<ConfirmRequest>,
    update_info: Option<UpdateInfo>,
    update_dismissed: bool,
}

impl UnrustApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cleanup_old_exe();
        let settings = Settings::load();
        match settings.theme_dark {
            Some(true) => cc.egui_ctx.set_visuals(egui::Visuals::dark()),
            Some(false) => cc.egui_ctx.set_visuals(egui::Visuals::light()),
            None => cc.egui_ctx.set_visuals(egui::Visuals::dark()),
        }
        let (tx, rx) = mpsc::channel();
        let elevated = is_elevated();
        let mut app = UnrustApp {
            tx,
            rx,
            settings,
            elevated,
            search: String::new(),
            search_focus_pending: true,
            group: Group::Apps,
            tab: Tab::Programs,
            apps: Vec::new(),
            apps_loaded: false,
            apps_loading: false,
            store_apps: Vec::new(),
            store_loaded: false,
            store_loading: false,
            startup_items: Vec::new(),
            startup_loaded: false,
            startup_loading: false,
            selected_id: None,
            checked: HashSet::new(),
            leftovers: Vec::new(),
            leftover_app_id: None,
            leftover_checked: HashSet::new(),
            tracker_before: None,
            tracker_changes: Vec::new(),
            tracker_checked: HashSet::new(),
            log_lines: Vec::new(),
            busy: true,
            confirm: None,
            update_info: None,
            update_dismissed: false,
        };
        app.log("unrust ready".to_string());
        app.spawn_load_apps();
        if app.settings.auto_check_updates {
            app.spawn_check_update();
        }
        app
    }

    /// Minimal i18n: English/Spanish for tab labels and main buttons.
    fn t(&self, en: &'static str, es: &'static str) -> &'static str {
        if self.settings.language == "es" {
            es
        } else {
            en
        }
    }

    fn log(&mut self, line: String) {
        self.log_lines.push(line);
        if self.log_lines.len() > 500 {
            let excess = self.log_lines.len() - 400;
            self.log_lines.drain(0..excess);
        }
    }

    // -- background spawns ---------------------------------------------------

    fn spawn_load_apps(&mut self) {
        if self.apps_loading {
            return;
        }
        self.apps_loading = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Busy(true));
            let apps = unrust_registry::enumerate_installed_apps();
            let _ = tx.send(Msg::AppsLoaded(apps));
            let _ = tx.send(Msg::Busy(false));
        });
    }

    fn spawn_load_store(&mut self) {
        if self.store_loading {
            return;
        }
        self.store_loading = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Busy(true));
            let apps = unrust_store::list_store_apps();
            let _ = tx.send(Msg::StoreLoaded(apps));
            let _ = tx.send(Msg::Busy(false));
        });
    }

    fn spawn_load_startup(&mut self) {
        if self.startup_loading {
            return;
        }
        self.startup_loading = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Busy(true));
            let items = unrust_startup::list_startup_items();
            let _ = tx.send(Msg::StartupLoaded(items));
            let _ = tx.send(Msg::Busy(false));
        });
    }

    fn spawn_scan(&mut self, app: InstalledApp) {
        if self.busy {
            self.log("another operation is running; please wait".to_string());
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Busy(true));
            let _ = tx.send(Msg::OpLog(format!(
                "scanning '{}' for leftovers…",
                app.name
            )));
            let items = unrust_scanner::scan_leftovers(&app);
            let _ = tx.send(Msg::ScanDone(app.id.clone(), items));
            let _ = tx.send(Msg::Busy(false));
        });
    }

    fn spawn_check_update(&self) {
        let tx = self.tx.clone();
        let current = env!("CARGO_PKG_VERSION").to_string();
        std::thread::spawn(move || match unrust_updater::check_for_update(&current) {
            Ok(Some(info)) => {
                let _ = tx.send(Msg::OpLog(format!("update available: v{}", info.version)));
                let _ = tx.send(Msg::UpdateFound(Some(info)));
            }
            Ok(None) => {
                let _ = tx.send(Msg::OpLog("unrust is up to date".to_string()));
                let _ = tx.send(Msg::UpdateFound(None));
            }
            Err(e) => {
                let _ = tx.send(Msg::OpLog(format!("update check failed: {e}")));
                let _ = tx.send(Msg::UpdateFound(None));
            }
        });
    }

    fn spawn_download_update(&mut self, info: UpdateInfo) {
        if self.busy {
            self.log("another operation is running; please wait".to_string());
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Busy(true));
            let dest = std::env::temp_dir().join("unrust-update.exe");
            let _ = tx.send(Msg::OpLog(format!("downloading unrust v{}…", info.version)));
            match unrust_updater::download_update(&info, &dest) {
                Ok(path) => {
                    let _ = tx.send(Msg::OpLog(format!("downloaded {}", path.display())));
                    match unrust_updater::apply_update(&path) {
                        Ok(()) => {
                            let _ = tx.send(Msg::OpLog("update applied, restarting…".to_string()));
                            let _ = tx.send(Msg::CloseApp);
                        }
                        Err(e) => {
                            let _ = tx.send(Msg::OpLog(format!("apply update failed: {e}")));
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Msg::OpLog(format!("download update failed: {e}")));
                }
            }
            let _ = tx.send(Msg::Busy(false));
        });
    }

    fn spawn_take_snapshot(&mut self) {
        if self.busy {
            self.log("another operation is running; please wait".to_string());
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Busy(true));
            let _ = tx.send(Msg::OpLog("taking snapshot…".to_string()));
            let snapshot = unrust_tracker::take_snapshot();
            let _ = tx.send(Msg::TrackerSnapDone(Box::new(snapshot)));
            let _ = tx.send(Msg::Busy(false));
        });
    }

    fn spawn_compare(&mut self) {
        if self.busy {
            self.log("another operation is running; please wait".to_string());
            return;
        }
        let Some(before) = self.tracker_before.clone() else {
            self.log("take a snapshot first".to_string());
            return;
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Busy(true));
            let _ = tx.send(Msg::OpLog(
                "taking second snapshot and comparing…".to_string(),
            ));
            let after = unrust_tracker::take_snapshot();
            let changes = unrust_tracker::diff_snapshots(&before, &after);
            let _ = tx.send(Msg::TrackerDiffDone(changes));
            let _ = tx.send(Msg::Busy(false));
        });
    }

    // -- message handling -----------------------------------------------------

    fn poll_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Busy(busy) => self.busy = busy,
                Msg::OpLog(line) => self.log(line),
                Msg::AppsLoaded(apps) => {
                    self.apps = apps;
                    self.apps_loaded = true;
                    self.apps_loading = false;
                    let selected = self.selected_id.clone();
                    if let Some(selected_id) = selected {
                        if !self.apps.iter().any(|a| a.id == selected_id) {
                            self.selected_id = None;
                            self.checked.remove(&selected_id);
                            self.leftovers.clear();
                            self.leftover_app_id = None;
                            self.leftover_checked.clear();
                        }
                    }
                }
                Msg::StoreLoaded(apps) => {
                    self.store_apps = apps;
                    self.store_loaded = true;
                    self.store_loading = false;
                }
                Msg::StartupLoaded(items) => {
                    self.startup_items = items;
                    self.startup_loaded = true;
                    self.startup_loading = false;
                }
                Msg::ScanDone(id, items) => {
                    self.leftover_checked = items.iter().map(|i| i.path.clone()).collect();
                    self.leftover_app_id = Some(id);
                    self.leftovers = items;
                }
                Msg::UpdateFound(info) => {
                    if info.is_some() {
                        self.update_dismissed = false;
                    }
                    self.update_info = info;
                }
                Msg::TrackerSnapDone(snapshot) => {
                    let count = snapshot.files.len();
                    self.log(format!(
                        "snapshot taken at {}, {} files",
                        local_time_hhmm(),
                        count
                    ));
                    self.tracker_before = Some(*snapshot);
                    self.tracker_changes.clear();
                    self.tracker_checked.clear();
                }
                Msg::TrackerDiffDone(changes) => {
                    let n = changes.len();
                    self.tracker_checked = changes.iter().map(|c| c.path.clone()).collect();
                    self.tracker_changes = changes;
                    self.log(format!("comparison complete: {n} change(s)"));
                }
                Msg::ReloadApps => {
                    self.apps_loaded = false;
                    self.spawn_load_apps();
                }
                Msg::ReloadStore => {
                    self.store_loaded = false;
                    self.spawn_load_store();
                }
                Msg::ReloadStartup => {
                    self.startup_loaded = false;
                    self.spawn_load_startup();
                }
                Msg::CloseApp => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    // -- selection / filtering -------------------------------------------------

    fn select_app(&mut self, id: String) {
        if self.selected_id.as_deref() != Some(id.as_str()) {
            self.selected_id = Some(id);
            self.leftovers.clear();
            self.leftover_app_id = None;
            self.leftover_checked.clear();
        }
    }

    fn selected_app(&self) -> Option<InstalledApp> {
        let selected_id = self.selected_id.as_ref()?;
        self.apps.iter().find(|a| &a.id == selected_id).cloned()
    }

    fn filtered_program_indices(&self) -> Vec<usize> {
        let mut idx: Vec<usize> = self
            .apps
            .iter()
            .enumerate()
            .filter(|(_, app)| app.group == self.group)
            .map(|(i, _)| i)
            .collect();
        let query = self.search.trim();
        if query.is_empty() {
            idx.sort_by(|&a, &b| {
                self.apps[a]
                    .name
                    .to_lowercase()
                    .cmp(&self.apps[b].name.to_lowercase())
            });
        } else {
            let mut scored: Vec<(usize, i32)> = idx
                .iter()
                .filter_map(|&i| {
                    let app = &self.apps[i];
                    let best = [
                        fuzzy_score(query, &app.name),
                        fuzzy_score(query, app.publisher_display()),
                    ]
                    .into_iter()
                    .flatten()
                    .max()?;
                    Some((i, best))
                })
                .collect();
            scored.sort_by(|a, b| {
                b.1.cmp(&a.1).then_with(|| {
                    self.apps[a.0]
                        .name
                        .to_lowercase()
                        .cmp(&self.apps[b.0].name.to_lowercase())
                })
            });
            idx = scored.into_iter().map(|(i, _)| i).collect();
        }
        idx
    }

    fn filtered_store_indices(&self) -> Vec<usize> {
        let query = self.search.trim().to_lowercase();
        let mut idx: Vec<usize> = self
            .store_apps
            .iter()
            .enumerate()
            .filter(|(_, app)| {
                query.is_empty()
                    || fuzzy_score(&query, &app.name).is_some()
                    || fuzzy_score(&query, app.publisher_display()).is_some()
            })
            .map(|(i, _)| i)
            .collect();
        idx.sort_by(|&a, &b| {
            self.store_apps[a]
                .name
                .to_lowercase()
                .cmp(&self.store_apps[b].name.to_lowercase())
        });
        idx
    }

    // -- confirm execution ------------------------------------------------------

    fn execute_confirm(&mut self, req: ConfirmRequest) {
        let ConfirmRequest { action, .. } = req;
        if self.busy {
            self.log("another operation is running; please wait".to_string());
            return;
        }
        match action {
            ConfirmAction::Uninstall { apps, mode } => {
                spawn_uninstall_worker(self.tx.clone(), apps, mode);
            }
            ConfirmAction::ForceRemove { app, items } => {
                self.leftovers.clear();
                self.leftover_app_id = None;
                self.leftover_checked.clear();
                spawn_force_remove_worker(self.tx.clone(), app, items);
            }
            ConfirmAction::StoreRemove { app } => {
                spawn_store_remove_worker(self.tx.clone(), app);
            }
            ConfirmAction::StartupRemove { item } => {
                spawn_startup_remove_worker(self.tx.clone(), item);
            }
            ConfirmAction::TrackerDelete { changes } => {
                spawn_tracker_delete_worker(self.tx.clone(), changes);
            }
        }
    }

    // -- panels -------------------------------------------------------------------

    fn show_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let hint_text = self.t("Search programs…", "Buscar programas…");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text(hint_text)
                        .desired_width(280.0),
                );
                if self.search_focus_pending {
                    resp.request_focus();
                    self.search_focus_pending = false;
                }

                let count = |group: Group| self.apps.iter().filter(|a| a.group == group).count();
                let groups = [
                    (
                        Group::Apps,
                        self.t("Apps", "Aplicaciones"),
                        count(Group::Apps),
                    ),
                    (
                        Group::System,
                        self.t("System", "Sistema"),
                        count(Group::System),
                    ),
                    (
                        Group::Hidden,
                        self.t("Hidden", "Ocultos"),
                        count(Group::Hidden),
                    ),
                ];
                for (group, label, n) in groups {
                    if ui
                        .selectable_label(self.group == group, format!("{label} ({n})"))
                        .clicked()
                    {
                        self.group = group;
                    }
                }

                if ui.button(self.t("Refresh", "Actualizar")).clicked() {
                    match self.tab {
                        Tab::Programs => self.spawn_load_apps(),
                        Tab::Store => {
                            self.store_loaded = false;
                            self.spawn_load_store();
                        }
                        Tab::Startup => {
                            self.startup_loaded = false;
                            self.spawn_load_startup();
                        }
                        Tab::Tracker => {}
                    }
                }

                let dark = ui.ctx().style().visuals.dark_mode;
                let theme_label = if dark {
                    self.t("☀ Light", "☀ Claro")
                } else {
                    self.t("☾ Dark", "☾ Oscuro")
                };
                if ui.button(theme_label).clicked() {
                    let new_dark = !dark;
                    ui.ctx().set_visuals(if new_dark {
                        egui::Visuals::dark()
                    } else {
                        egui::Visuals::light()
                    });
                    self.settings.theme_dark = Some(new_dark);
                    self.settings.save();
                }

                if !self.elevated
                    && ui
                        .button(self.t("Restart as administrator", "Reiniciar como administrador"))
                        .clicked()
                {
                    if relaunch_elevated() {
                        self.log("restarting elevated…".to_string());
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        self.log("failed to restart elevated (elevation was declined)".to_string());
                    }
                }

                if self.busy {
                    ui.spinner();
                }
            });

            ui.horizontal(|ui| {
                let tabs = [
                    (Tab::Programs, self.t("Programs", "Programas")),
                    (Tab::Store, self.t("Store apps", "Tienda")),
                    (Tab::Startup, self.t("Startup", "Inicio")),
                    (Tab::Tracker, self.t("Tracker", "Rastreador")),
                ];
                for (tab, label) in tabs {
                    if ui.selectable_label(self.tab == tab, label).clicked() {
                        self.tab = tab;
                        match tab {
                            Tab::Store if !self.store_loaded => self.spawn_load_store(),
                            Tab::Startup if !self.startup_loaded => self.spawn_load_startup(),
                            _ => {}
                        }
                    }
                }
            });
        });
    }

    fn show_update_banner(&mut self, ctx: &egui::Context) {
        let Some(info) = self.update_info.clone() else {
            return;
        };
        egui::TopBottomPanel::top("update_banner").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("unrust v{} is available", info.version)).strong(),
                );
                let download_info = info.clone();
                if ui
                    .button(self.t("Download & install", "Descargar e instalar"))
                    .clicked()
                {
                    self.update_dismissed = true;
                    self.spawn_download_update(download_info);
                }
                if ui.button(self.t("Dismiss", "Descartar")).clicked() {
                    self.update_dismissed = true;
                }
            });
        });
    }

    fn show_footer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("footer")
            .exact_height(30.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let mut auto = self.settings.auto_check_updates;
                    if ui
                        .checkbox(
                            &mut auto,
                            self.t(
                                "Check for updates automatically",
                                "Buscar actualizaciones automáticamente",
                            ),
                        )
                        .changed()
                    {
                        self.settings.auto_check_updates = auto;
                        self.settings.save();
                    }
                    if ui.button(self.t("Check now", "Buscar ahora")).clicked() {
                        self.spawn_check_update();
                    }
                    ui.separator();
                    ui.label(self.t("Language:", "Idioma:"));
                    if ui
                        .selectable_label(self.settings.language != "es", "EN")
                        .clicked()
                    {
                        self.settings.language = "en".to_string();
                        self.settings.save();
                    }
                    if ui
                        .selectable_label(self.settings.language == "es", "ES")
                        .clicked()
                    {
                        self.settings.language = "es".to_string();
                        self.settings.save();
                    }
                    ui.separator();
                    if self.busy {
                        ui.spinner();
                        ui.label(self.t("Working…", "Trabajando…"));
                    }
                });
            });
    }

    fn show_log_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("log_panel")
            .resizable(true)
            .default_height(150.0)
            .show(ctx, |ui| {
                egui::CollapsingHeader::new(self.t("Log", "Registro"))
                    .default_open(true)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .max_height(110.0)
                            .show(ui, |ui| {
                                if self.log_lines.is_empty() {
                                    ui.label("—");
                                }
                                for line in &self.log_lines {
                                    ui.label(egui::RichText::new(line).monospace().size(11.0));
                                }
                            });
                    });
            });
    }

    fn show_programs(&mut self, ui: &mut egui::Ui) {
        if !self.apps_loaded && self.apps.is_empty() {
            ui.label(self.t("Loading programs…", "Cargando programas…"));
            return;
        }

        if !self.checked.is_empty() {
            let n = self.checked.len();
            ui.horizontal(|ui| {
                ui.label(format!("{n} selected"));
                let label = format!(
                    "{} ({n})",
                    self.t("Uninstall selected", "Desinstalar seleccionados")
                );
                if ui.button(label).clicked() {
                    let apps: Vec<InstalledApp> = self
                        .apps
                        .iter()
                        .filter(|a| self.checked.contains(&a.id))
                        .cloned()
                        .collect();
                    self.confirm = Some(uninstall_confirm(apps, UninstallMode::Normal));
                }
                if ui
                    .button(self.t("Clear selection", "Limpiar selección"))
                    .clicked()
                {
                    self.checked.clear();
                }
            });
            ui.separator();
        }

        let filtered = self.filtered_program_indices();
        let total = filtered.len();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT, total, |ui, rows| {
                for row in rows {
                    let Some(&idx) = filtered.get(row) else {
                        continue;
                    };
                    let app = self.apps[idx].clone();
                    ui.horizontal(|ui| {
                        let mut checked = self.checked.contains(&app.id);
                        if ui.checkbox(&mut checked, "").changed() {
                            if checked {
                                self.checked.insert(app.id.clone());
                            } else {
                                self.checked.remove(&app.id);
                            }
                        }
                        draw_avatar(ui, &app.name);
                        let is_selected = self.selected_id.as_deref() == Some(app.id.as_str());
                        let name_label = if app.is_recent(30) {
                            egui::RichText::new(truncate_str(&app.name, 36))
                                .color(egui::Color32::from_rgb(255, 140, 0))
                        } else {
                            egui::RichText::new(truncate_str(&app.name, 36))
                        };
                        let resp = ui.selectable_label(is_selected, name_label);
                        let clicked = resp.clicked();
                        let _ = resp.on_hover_text(app.name.clone());
                        if clicked {
                            self.select_app(app.id.clone());
                        }
                        let _ = ui
                            .label(truncate_str(app.publisher_display(), 24))
                            .on_hover_text(app.publisher_display().to_string());
                        ui.label(truncate_str(app.version.as_deref().unwrap_or(""), 14));
                        ui.label(crate::fmt_size_opt(app.estimated_size_bytes));
                        ui.label(fmt_date_opt(&app));
                    });
                }
            });
    }

    fn show_store(&mut self, ui: &mut egui::Ui) {
        if !self.store_loaded {
            ui.label(self.t("Loading Store apps…", "Cargando apps de la tienda…"));
            if ui.button(self.t("Load", "Cargar")).clicked() {
                self.spawn_load_store();
            }
            return;
        }
        let filtered = self.filtered_store_indices();
        if filtered.is_empty() {
            ui.label(self.t(
                "No Store apps found.",
                "No se encontraron apps de la tienda.",
            ));
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for idx in filtered {
                    let app = self.store_apps[idx].clone();
                    ui.horizontal(|ui| {
                        draw_avatar(ui, &app.name);
                        let _ = ui
                            .label(truncate_str(&app.name, 36))
                            .on_hover_text(app.name.clone());
                        let _ = ui
                            .label(truncate_str(app.publisher_display(), 28))
                            .on_hover_text(app.publisher_display().to_string());
                        ui.label(truncate_str(app.version.as_deref().unwrap_or(""), 16));
                        if let Some(loc) = &app.install_location {
                            let _ = ui
                                .label(truncate_str(&loc.display().to_string(), 40))
                                .on_hover_text(loc.display().to_string());
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(self.t("Remove", "Quitar")).clicked() {
                                self.confirm = Some(store_remove_confirm(app.clone()));
                            }
                        });
                    });
                    ui.separator();
                }
            });
    }

    fn show_startup(&mut self, ui: &mut egui::Ui) {
        if !self.startup_loaded {
            ui.label(self.t("Loading startup items…", "Cargando elementos de inicio…"));
            if ui.button(self.t("Load", "Cargar")).clicked() {
                self.spawn_load_startup();
            }
            return;
        }
        let query = self.search.trim().to_lowercase();
        let items: Vec<StartupItem> = self
            .startup_items
            .iter()
            .filter(|item| {
                query.is_empty()
                    || fuzzy_score(&query, &item.name).is_some()
                    || fuzzy_score(&query, &item.command).is_some()
            })
            .cloned()
            .collect();
        if items.is_empty() {
            ui.label(self.t(
                "No startup items found.",
                "No se encontraron elementos de inicio.",
            ));
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in items {
                    ui.horizontal(|ui| {
                        let _ = ui
                            .label(egui::RichText::new(truncate_str(&item.name, 24)).strong())
                            .on_hover_text(item.name.clone());
                        let state = if item.enabled {
                            egui::RichText::new(self.t("enabled", "activado"))
                                .color(egui::Color32::from_rgb(80, 200, 120))
                        } else {
                            egui::RichText::new(self.t("disabled", "desactivado")).weak()
                        };
                        ui.label(state);
                        ui.label(item.kind.clone());
                        let _ = ui
                            .label(truncate_str(&item.location, 26))
                            .on_hover_text(item.location.clone());
                        let _ = ui
                            .label(truncate_str(&item.command, 44))
                            .on_hover_text(item.command.clone());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(self.t("Remove", "Quitar")).clicked() {
                                self.confirm = Some(startup_remove_confirm(item.clone()));
                            }
                            let verb = if item.enabled {
                                self.t("Disable", "Desactivar")
                            } else {
                                self.t("Enable", "Activar")
                            };
                            if ui.button(verb).clicked() {
                                let tx = self.tx.clone();
                                let item = item.clone();
                                let target = !item.enabled;
                                std::thread::spawn(move || {
                                    let _ = tx.send(Msg::Busy(true));
                                    let word = if target { "enabled" } else { "disabled" };
                                    match unrust_startup::set_enabled(&item, target) {
                                        Ok(()) => {
                                            let _ = tx.send(Msg::OpLog(format!(
                                                "'{}' {word}",
                                                item.name
                                            )));
                                        }
                                        Err(e) => {
                                            let _ = tx.send(Msg::OpLog(format!(
                                                "error updating '{}': {e}",
                                                item.name
                                            )));
                                        }
                                    }
                                    let _ = tx.send(Msg::ReloadStartup);
                                    let _ = tx.send(Msg::Busy(false));
                                });
                            }
                        });
                    });
                    ui.separator();
                }
            });
    }

    fn show_tracker(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .button(self.t("Start monitoring", "Iniciar seguimiento"))
                .clicked()
            {
                self.spawn_take_snapshot();
            }
            let can_compare = self.tracker_before.is_some();
            if ui
                .add_enabled(
                    can_compare,
                    egui::Button::new(self.t("Stop & compare", "Detener y comparar")),
                )
                .clicked()
            {
                self.spawn_compare();
            }
            let n_checked = self.tracker_checked.len();
            let delete_label = format!(
                "{} ({n_checked})",
                self.t(
                    "Delete selected tracked items",
                    "Eliminar elementos seleccionados"
                )
            );
            if ui
                .add_enabled(n_checked > 0, egui::Button::new(delete_label))
                .clicked()
            {
                let changes: Vec<TrackedChange> = self
                    .tracker_changes
                    .iter()
                    .filter(|c| self.tracker_checked.contains(&c.path))
                    .cloned()
                    .collect();
                self.confirm = Some(tracker_delete_confirm(changes));
            }
        });

        if let Some(snapshot) = &self.tracker_before {
            ui.label(format!(
                "Snapshot: {} files (taken {})",
                snapshot.files.len(),
                fmt_unix_hms(snapshot.taken_at_unix)
            ));
        } else {
            ui.label(self.t(
                "Take a snapshot, install something, then stop & compare.",
                "Tome una snapshot, instale algo y luego detenga y compare.",
            ));
        }
        ui.separator();

        if self.tracker_changes.is_empty() {
            ui.label(self.t("No changes detected yet.", "Aún no se detectaron cambios."));
            return;
        }
        let indices: Vec<usize> = (0..self.tracker_changes.len()).collect();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for idx in indices {
                    let change = self.tracker_changes[idx].clone();
                    ui.horizontal(|ui| {
                        let mut checked = self.tracker_checked.contains(&change.path);
                        if ui.checkbox(&mut checked, "").changed() {
                            if checked {
                                self.tracker_checked.insert(change.path.clone());
                            } else {
                                self.tracker_checked.remove(&change.path);
                            }
                        }
                        let (label, color) = match change.kind {
                            TrackedKind::Created => (
                                self.t("Created", "Creado"),
                                egui::Color32::from_rgb(80, 200, 120),
                            ),
                            TrackedKind::Modified => (
                                self.t("Modified", "Modificado"),
                                egui::Color32::from_rgb(240, 180, 60),
                            ),
                            TrackedKind::RegistryKey => (
                                self.t("RegistryKey", "Clave de registro"),
                                egui::Color32::from_rgb(110, 160, 255),
                            ),
                        };
                        ui.label(egui::RichText::new(label).color(color));
                        let _ = ui
                            .label(truncate_str(&change.path.display().to_string(), 72))
                            .on_hover_text(change.path.display().to_string());
                        if change.kind == TrackedKind::RegistryKey {
                            ui.label("—");
                        } else {
                            ui.label(crate::fmt_size(change.size_bytes));
                        }
                    });
                }
            });
    }

    fn show_detail(&mut self, ctx: &egui::Context, app: InstalledApp) {
        egui::SidePanel::right("detail_panel")
            .default_width(360.0)
            .min_width(280.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(&app.name).size(18.0).strong());
                detail_row(ui, "Version", app.version.as_deref().unwrap_or("—"));
                detail_row(ui, "Publisher", app.publisher_display());
                detail_row(ui, "Size", &crate::fmt_size_opt(app.estimated_size_bytes));
                detail_row(ui, "Installed", &fmt_date_opt(&app));
                let location = app
                    .install_location
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "—".to_string());
                detail_row(ui, "Location", &location);
                let source = match &app.source {
                    Source::Registry { .. } => app
                        .source
                        .registry_location()
                        .map(|loc| loc.display_path())
                        .unwrap_or_else(|| "registry".to_string()),
                    Source::Store { package_full_name } => {
                        format!("Store: {package_full_name}")
                    }
                };
                detail_row(ui, "Source", &source);
                if let Some(cmd) = &app.uninstall_string {
                    ui.label(egui::RichText::new(cmd).monospace().size(11.0));
                }
                ui.separator();

                let has_normal = app
                    .uninstall_string
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                let has_quiet = has_normal
                    || app
                        .quiet_uninstall_string
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            has_normal,
                            egui::Button::new(self.t("Uninstall", "Desinstalar")),
                        )
                        .clicked()
                    {
                        self.confirm =
                            Some(uninstall_confirm(vec![app.clone()], UninstallMode::Normal));
                    }
                    if ui
                        .add_enabled(
                            has_quiet,
                            egui::Button::new(self.t("Quiet uninstall", "Desinstalar silencioso")),
                        )
                        .clicked()
                    {
                        self.confirm =
                            Some(uninstall_confirm(vec![app.clone()], UninstallMode::Quiet));
                    }
                });
                if ui
                    .button(self.t("Scan leftovers", "Buscar restos"))
                    .clicked()
                {
                    self.spawn_scan(app.clone());
                }

                if self.leftover_app_id.as_deref() == Some(app.id.as_str()) {
                    ui.separator();
                    ui.label(
                        egui::RichText::new(format!(
                            "{} ({}):",
                            self.t("Leftovers", "Restos"),
                            self.leftovers.len()
                        ))
                        .strong(),
                    );
                    let selected_size: u64 = self
                        .leftovers
                        .iter()
                        .filter(|item| self.leftover_checked.contains(&item.path))
                        .map(|item| item.size_bytes)
                        .sum();
                    ui.label(format!(
                        "{}: {}",
                        self.t("Selected size", "Tamaño seleccionado"),
                        crate::fmt_size(selected_size)
                    ));
                    ui.horizontal(|ui| {
                        if ui
                            .button(self.t("Select all", "Seleccionar todo"))
                            .clicked()
                        {
                            self.leftover_checked =
                                self.leftovers.iter().map(|i| i.path.clone()).collect();
                        }
                        if ui
                            .button(self.t("Select none", "Seleccionar ninguno"))
                            .clicked()
                        {
                            self.leftover_checked.clear();
                        }
                    });

                    if self.leftovers.is_empty() {
                        ui.label(self.t("No leftovers found.", "No se encontraron restos."));
                    } else {
                        let indices: Vec<usize> = (0..self.leftovers.len()).collect();
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .max_height(200.0)
                            .show(ui, |ui| {
                                for idx in indices {
                                    let item = self.leftovers[idx].clone();
                                    ui.horizontal(|ui| {
                                        let mut checked =
                                            self.leftover_checked.contains(&item.path);
                                        if ui.checkbox(&mut checked, "").changed() {
                                            if checked {
                                                self.leftover_checked.insert(item.path.clone());
                                            } else {
                                                self.leftover_checked.remove(&item.path);
                                            }
                                        }
                                        let _ = ui
                                            .label(truncate_str(
                                                &item.path.display().to_string(),
                                                38,
                                            ))
                                            .on_hover_text(item.path.display().to_string());
                                        ui.label(format!(
                                            "{:?} · {} · {}",
                                            item.kind,
                                            item.confidence,
                                            crate::fmt_size(item.size_bytes)
                                        ));
                                    });
                                }
                            });
                    }

                    let any_checked = !self.leftover_checked.is_empty();
                    if ui
                        .add_enabled(
                            any_checked,
                            egui::Button::new(
                                self.t(
                                    "Remove selected leftovers",
                                    "Eliminar restos seleccionados",
                                ),
                            ),
                        )
                        .clicked()
                    {
                        let items: Vec<LeftoverItem> = self
                            .leftovers
                            .iter()
                            .filter(|item| self.leftover_checked.contains(&item.path))
                            .cloned()
                            .collect();
                        self.confirm = Some(force_remove_confirm(app.clone(), items));
                    }
                }
            });
    }

    fn show_confirm(&mut self, ctx: &egui::Context) {
        let Some(req) = self.confirm.clone() else {
            return;
        };
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new(req.title.clone())
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(470.0);
                ui.label(req.body.clone());
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(req.note.clone())
                        .color(egui::Color32::from_rgb(220, 120, 40)),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(self.t("Cancel", "Cancelar")).clicked() {
                        cancelled = true;
                    }
                    if ui
                        .button(egui::RichText::new(self.t("Confirm", "Confirmar")).strong())
                        .clicked()
                    {
                        confirmed = true;
                    }
                });
            });
        if cancelled {
            self.confirm = None;
        }
        if confirmed {
            if let Some(req) = self.confirm.take() {
                self.execute_confirm(req);
            }
        }
    }
}

impl eframe::App for UnrustApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_messages(ctx);
        self.show_top_bar(ctx);
        if self.update_info.is_some() && !self.update_dismissed {
            self.show_update_banner(ctx);
        }
        if let Some(app) = self.selected_app() {
            self.show_detail(ctx, app);
        }
        self.show_footer(ctx);
        self.show_log_panel(ctx);
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Programs => self.show_programs(ui),
            Tab::Store => self.show_store(ui),
            Tab::Startup => self.show_startup(ui),
            Tab::Tracker => self.show_tracker(ui),
        });
        self.show_confirm(ctx);
        if self.busy {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }
}

// ---------------------------------------------------------------------------
// Confirm dialogs
// ---------------------------------------------------------------------------

fn uninstall_confirm(apps: Vec<InstalledApp>, mode: UninstallMode) -> ConfirmRequest {
    let (title, explanation) = match mode {
        UninstallMode::Normal => (
            "Confirm uninstall",
            "The program's own uninstaller will run.",
        ),
        UninstallMode::Quiet => (
            "Confirm quiet uninstall",
            "A silent uninstall will be attempted (some installers may still show UI).",
        ),
    };
    let body = if apps.len() == 1 {
        format!("Uninstall '{}'?\n\n{explanation}", apps[0].name)
    } else {
        let mut body = format!("Uninstall {} programs?\n\n{explanation}\n", apps.len());
        for app in apps.iter().take(10) {
            body.push_str(&format!("- {}\n", app.name));
        }
        if apps.len() > 10 {
            body.push_str(&format!("… and {} more\n", apps.len() - 10));
        }
        body
    };
    ConfirmRequest {
        title: title.to_string(),
        body,
        note: "This is consequential: the uninstaller may remove files, registry \
               keys and services, and may ask for a reboot. unrust cannot undo \
               a normal uninstall."
            .to_string(),
        action: ConfirmAction::Uninstall { apps, mode },
    }
}

fn force_remove_confirm(app: InstalledApp, items: Vec<LeftoverItem>) -> ConfirmRequest {
    let total: u64 = items.iter().map(|i| i.size_bytes).sum();
    ConfirmRequest {
        title: "Confirm force remove".to_string(),
        body: format!(
            "Force-remove '{}'?\n\n{} selected leftover item(s) ({}) will be deleted, \
             along with the app's uninstall key.",
            app.name,
            items.len(),
            crate::fmt_size(total)
        ),
        note: "Registry keys are backed up (.reg files) to %TEMP%\\unrust-backups \
               before deletion. File deletions are permanent."
            .to_string(),
        action: ConfirmAction::ForceRemove { app, items },
    }
}

fn store_remove_confirm(app: InstalledApp) -> ConfirmRequest {
    let package = match &app.source {
        Source::Store { package_full_name } => package_full_name.clone(),
        Source::Registry { .. } => String::new(),
    };
    ConfirmRequest {
        title: "Confirm Store app removal".to_string(),
        body: format!("Remove Store app '{}'?\n\nPackage: {package}", app.name),
        note: "This runs Remove-AppxPackage and permanently removes the package \
               for the current user."
            .to_string(),
        action: ConfirmAction::StoreRemove { app },
    }
}

fn startup_remove_confirm(item: StartupItem) -> ConfirmRequest {
    ConfirmRequest {
        title: "Confirm startup removal".to_string(),
        body: format!(
            "Permanently remove startup item '{}'?\n\n{}\n{}",
            item.name, item.location, item.command
        ),
        note: "This deletes the entry. Disabling it instead would be reversible.".to_string(),
        action: ConfirmAction::StartupRemove { item },
    }
}

fn tracker_delete_confirm(changes: Vec<TrackedChange>) -> ConfirmRequest {
    ConfirmRequest {
        title: "Confirm tracked-item deletion".to_string(),
        body: format!(
            "Delete {} selected tracked item(s)?\n\nCreated/modified files will be \
             removed from disk and new registry keys will be deleted.",
            changes.len()
        ),
        note: "This is permanent and no backup is made. Review the list carefully.".to_string(),
        action: ConfirmAction::TrackerDelete { changes },
    }
}

// ---------------------------------------------------------------------------
// Background workers (thread bodies)
// ---------------------------------------------------------------------------

fn spawn_uninstall_worker(tx: Sender<Msg>, apps: Vec<InstalledApp>, mode: UninstallMode) {
    std::thread::spawn(move || {
        let _ = tx.send(Msg::Busy(true));
        for app in &apps {
            let _ = tx.send(Msg::OpLog(format!(
                "uninstalling '{}' ({mode:?})…",
                app.name
            )));
            match unrust_uninstall::run_uninstall(app, mode) {
                Ok(outcome) => {
                    let success = outcome.success;
                    let _ = tx.send(Msg::OpLog(outcome.message));
                    if success {
                        let items = unrust_scanner::scan_leftovers(app);
                        let _ = tx.send(Msg::OpLog(format!(
                            "  leftovers for '{}': {} found",
                            app.name,
                            items.len()
                        )));
                        for item in &items {
                            let _ = tx.send(Msg::OpLog(format!(
                                "    {:?} {} (confidence {}, {})",
                                item.kind,
                                item.path.display(),
                                item.confidence,
                                crate::fmt_size(item.size_bytes)
                            )));
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Msg::OpLog(format!(
                        "error uninstalling '{}': {e}",
                        app.name
                    )));
                }
            }
        }
        let _ = tx.send(Msg::ReloadApps);
        let _ = tx.send(Msg::Busy(false));
    });
}

fn spawn_force_remove_worker(tx: Sender<Msg>, app: InstalledApp, items: Vec<LeftoverItem>) {
    std::thread::spawn(move || {
        let _ = tx.send(Msg::Busy(true));
        let backup_dir = std::env::temp_dir().join("unrust-backups");
        let _ = tx.send(Msg::OpLog(format!(
            "force-removing '{}' ({} item(s), backups in {})…",
            app.name,
            items.len(),
            backup_dir.display()
        )));
        match unrust_uninstall::force_remove(&app, &items, &backup_dir) {
            Ok(lines) => {
                for line in lines {
                    let _ = tx.send(Msg::OpLog(line));
                }
            }
            Err(e) => {
                let _ = tx.send(Msg::OpLog(format!(
                    "force-remove failed for '{}': {e}",
                    app.name
                )));
            }
        }
        let _ = tx.send(Msg::ReloadApps);
        let _ = tx.send(Msg::Busy(false));
    });
}

fn spawn_store_remove_worker(tx: Sender<Msg>, app: InstalledApp) {
    std::thread::spawn(move || {
        let _ = tx.send(Msg::Busy(true));
        let _ = tx.send(Msg::OpLog(format!("removing Store app '{}'…", app.name)));
        match unrust_store::remove_store_app(&app) {
            Ok(message) => {
                let _ = tx.send(Msg::OpLog(message));
            }
            Err(e) => {
                let _ = tx.send(Msg::OpLog(format!("error removing '{}': {e}", app.name)));
            }
        }
        let _ = tx.send(Msg::ReloadStore);
        let _ = tx.send(Msg::Busy(false));
    });
}

fn spawn_startup_remove_worker(tx: Sender<Msg>, item: StartupItem) {
    std::thread::spawn(move || {
        let _ = tx.send(Msg::Busy(true));
        match unrust_startup::remove_item(&item) {
            Ok(()) => {
                let _ = tx.send(Msg::OpLog(format!("removed startup item '{}'", item.name)));
            }
            Err(e) => {
                let _ = tx.send(Msg::OpLog(format!(
                    "error removing startup item '{}': {e}",
                    item.name
                )));
            }
        }
        let _ = tx.send(Msg::ReloadStartup);
        let _ = tx.send(Msg::Busy(false));
    });
}

fn spawn_tracker_delete_worker(tx: Sender<Msg>, changes: Vec<TrackedChange>) {
    std::thread::spawn(move || {
        let _ = tx.send(Msg::Busy(true));
        for change in &changes {
            match change.kind {
                TrackedKind::Created | TrackedKind::Modified => {
                    match delete_tracked_path(&change.path) {
                        Ok(line) => {
                            let _ = tx.send(Msg::OpLog(line));
                        }
                        Err(e) => {
                            let _ = tx.send(Msg::OpLog(e));
                        }
                    }
                }
                TrackedKind::RegistryKey => {
                    let display = change.path.to_string_lossy().into_owned();
                    match parse_tracker_registry_path(&display) {
                        Some(loc) => match unrust_registry::delete_tree(&loc) {
                            Ok(()) => {
                                let _ = tx.send(Msg::OpLog(format!(
                                    "deleted registry key: {}",
                                    loc.display_path()
                                )));
                            }
                            Err(e) => {
                                let _ = tx.send(Msg::OpLog(format!(
                                    "warning: could not delete registry key {}: {e}",
                                    loc.display_path()
                                )));
                            }
                        },
                        None => {
                            let _ = tx.send(Msg::OpLog(format!(
                                "warning: skipping unparsable registry path '{display}'"
                            )));
                        }
                    }
                }
            }
        }
        let _ = tx.send(Msg::OpLog(format!(
            "tracker cleanup done ({} item(s) processed)",
            changes.len()
        )));
        let _ = tx.send(Msg::TrackerDiffDone(Vec::new()));
        let _ = tx.send(Msg::Busy(false));
    });
}

fn delete_tracked_path(path: &Path) -> Result<String, String> {
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() && !md.file_type().is_symlink() => std::fs::remove_dir_all(path)
            .map(|()| format!("deleted dir {}", path.display()))
            .map_err(|e| format!("could not delete {}: {e}", path.display())),
        Ok(_) => std::fs::remove_file(path)
            .map(|()| format!("deleted file {}", path.display()))
            .map_err(|e| format!("could not delete {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(format!("already gone: {}", path.display()))
        }
        Err(e) => Err(format!("could not inspect {}: {e}", path.display())),
    }
}

/// Parse a tracker display path (`HKLM\...`, `HKLM64\...`, `HKLM32\...`,
/// `HKCU\...`) into a [`RegistryLocation`] below the hive root.
fn parse_tracker_registry_path(s: &str) -> Option<RegistryLocation> {
    let prefixes: [(&str, Hive, RegView); 4] = [
        ("HKLM32", Hive::Hklm, RegView::View32),
        ("HKLM64", Hive::Hklm, RegView::View64),
        ("HKLM", Hive::Hklm, RegView::View64),
        ("HKCU", Hive::Hkcu, RegView::CurrentUser),
    ];
    for (prefix, hive, view) in prefixes {
        let head = s.get(..prefix.len())?;
        if !head.eq_ignore_ascii_case(prefix) {
            continue;
        }
        let rest = &s[prefix.len()..];
        if !matches!(rest.chars().next(), Some('\\') | Some('/')) {
            continue;
        }
        let path = rest.trim_start_matches(['\\', '/']);
        if path.is_empty() {
            return None;
        }
        return Some(RegistryLocation::new(hive, view, path.replace('/', "\\")));
    }
    None
}

// ---------------------------------------------------------------------------
// Small helpers / rendering bits
// ---------------------------------------------------------------------------

fn detail_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).strong());
        ui.label(value);
    });
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn fmt_date_opt(app: &InstalledApp) -> String {
    match app.install_date {
        Some(d) => fmt_date(d),
        None => app
            .install_date_raw
            .clone()
            .unwrap_or_else(|| "—".to_string()),
    }
}

fn fmt_date(d: DateVal) -> String {
    format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
}

fn fmt_unix_hms(secs: i64) -> String {
    let h = secs.div_euclid(3600).rem_euclid(24);
    let m = secs.div_euclid(60).rem_euclid(60);
    let s = secs.rem_euclid(60);
    format!("{h:02}:{m:02}:{s:02}")
}

fn initials(name: &str) -> String {
    let mut out = String::new();
    for word in name.split_whitespace().take(2) {
        if let Some(ch) = word.chars().next() {
            out.extend(ch.to_uppercase());
        }
    }
    if out.is_empty() {
        "?".to_string()
    } else {
        out
    }
}

fn avatar_color(name: &str) -> egui::Color32 {
    const PALETTE: [egui::Color32; 8] = [
        egui::Color32::from_rgb(66, 133, 244),
        egui::Color32::from_rgb(219, 68, 55),
        egui::Color32::from_rgb(244, 160, 0),
        egui::Color32::from_rgb(15, 157, 88),
        egui::Color32::from_rgb(171, 71, 188),
        egui::Color32::from_rgb(0, 172, 193),
        egui::Color32::from_rgb(121, 85, 72),
        egui::Color32::from_rgb(84, 110, 122),
    ];
    let mut hash: u32 = 5381;
    for byte in name.bytes() {
        hash = hash.wrapping_mul(33).wrapping_add(u32::from(byte));
    }
    PALETTE[(hash % PALETTE.len() as u32) as usize]
}

fn draw_avatar(ui: &mut egui::Ui, name: &str) {
    let (rect, _response) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
    let color = avatar_color(name);
    ui.painter()
        .rect_filled(rect, egui::Rounding::same(8.0), color);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initials(name),
        egui::FontId::proportional(12.0),
        egui::Color32::WHITE,
    );
}

/// Delete a stale `<exe>.old.exe` left next to the running executable by a
/// previous self-update. Errors (one are expected on the first runs, or
/// when the file is locked) are ignored.
fn cleanup_old_exe() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("old.exe");
        let _ = std::fs::remove_file(old);
    }
}

#[cfg(windows)]
fn local_time_hhmm() -> String {
    #[repr(C)]
    struct SystemTimeW {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(system_time: *mut SystemTimeW);
    }
    let mut st: SystemTimeW = unsafe { std::mem::zeroed() };
    // SAFETY: st is a valid, zeroed SYSTEMTIME.
    unsafe {
        GetLocalTime(&mut st);
    }
    format!("{:02}:{:02}", st.hour, st.minute)
}

#[cfg(not(windows))]
fn local_time_hhmm() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let h = secs.div_euclid(3600).rem_euclid(24);
    let m = secs.div_euclid(60).rem_euclid(60);
    format!("{h:02}:{m:02}")
}

// ---------------------------------------------------------------------------
// Elevation (Win32 FFI)
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(
        process_handle: *mut std::ffi::c_void,
        desired_access: u32,
        token_handle: *mut *mut std::ffi::c_void,
    ) -> i32;
    fn GetTokenInformation(
        token_handle: *mut std::ffi::c_void,
        token_class: i32,
        token_information: *mut std::ffi::c_void,
        token_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
}

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> *mut std::ffi::c_void;
}

/// True when the current process token is elevated (TokenElevation = 20).
#[cfg(windows)]
fn is_elevated() -> bool {
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ELEVATION_CLASS: i32 = 20;

    #[repr(C)]
    struct TokenElevation {
        token_is_elevated: u32,
    }

    // SAFETY: standard token query; the buffer matches the class size.
    unsafe {
        let mut token: *mut std::ffi::c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return false;
        }
        let mut elevation = TokenElevation {
            token_is_elevated: 0,
        };
        let mut returned: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TOKEN_ELEVATION_CLASS,
            &mut elevation as *mut TokenElevation as *mut std::ffi::c_void,
            std::mem::size_of::<TokenElevation>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.token_is_elevated != 0
    }
}

#[cfg(not(windows))]
fn is_elevated() -> bool {
    false
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Relaunch the current executable elevated via ShellExecuteW "runas".
/// Returns true when the shell accepted the request (result > 32).
#[cfg(windows)]
fn relaunch_elevated() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let params: Vec<String> = std::env::args().skip(1).collect();
    let params_str = params.join(" ");
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let parameters = wide(&params_str);
    // SAFETY: all strings are NUL-terminated UTF-16; null hwnd/directory are allowed.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            parameters.as_ptr(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    result as isize > 32
}

#[cfg(not(windows))]
fn relaunch_elevated() -> bool {
    false
}
