use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, Sender};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita::prelude::*;

use parch_backup::events::{BackupPhase, ProgressEvent};

use super::backup::build_backup_page;
use super::restore::{build_restore_page, show_backup_preview};
use super::transfer::build_transfer_page;

const APP_ID: &str = "com.parchlinux.backup";
const RESOURCE_PREFIX: &str = "/com/parchlinux/backup";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ActiveJob {
    Backup,
    Restore,
    Transfer,
}

pub(super) fn ui_path(name: &str) -> String {
    format!("{RESOURCE_PREFIX}/ui/{name}.ui")
}

/// Shared job state coordinated across Backup, Restore, and Transfer pages.
#[derive(Clone)]
pub(super) struct JobCoordinator {
    pub tx: Sender<ProgressEvent>,
    pub running: Rc<Cell<bool>>,
    pub active_job: Rc<Cell<ActiveJob>>,
    pub transfer_has_fraction: Rc<Cell<bool>>,
    pub cancel: Arc<AtomicBool>,
    pub toast_overlay: libadwaita::ToastOverlay,
}

impl JobCoordinator {
    pub fn set_active_job(&self, job: ActiveJob) {
        self.active_job.set(job);
    }

    pub fn show_toast(&self, message: &str) {
        let toast = libadwaita::Toast::new(message);
        toast.set_timeout(4);
        self.toast_overlay.add_toast(toast);
    }
}

pub(super) fn run_app() {
    register_resources();

    let app = libadwaita::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_startup(|app| {
        if let Some(display) = gdk::Display::default() {
            let icon_theme = gtk4::IconTheme::for_display(&display);
            icon_theme.add_search_path("data/icons/hicolor/scalable/apps");
            icon_theme.add_search_path("assets");
            icon_theme.add_search_path("/usr/share/icons/hicolor/scalable/apps");

            let provider = gtk4::CssProvider::new();
            provider.load_from_resource(&format!("{RESOURCE_PREFIX}/style.css"));
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        app.set_accels_for_action("win.switch-tab('backup')", &["<Control>1"]);
        app.set_accels_for_action("win.switch-tab('restore')", &["<Control>2"]);
        app.set_accels_for_action("win.switch-tab('transfer')", &["<Control>3"]);
        app.set_accels_for_action("win.open-archive", &["<Control>o"]);
        app.set_accels_for_action("win.refresh-recent", &["<Control>r"]);
        app.set_accels_for_action("win.show-shortcuts", &["<Control>question", "F1"]);
        app.set_accels_for_action("win.quit", &["<Control>q"]);
    });

    app.connect_activate(|app| build_ui(app, None));
    app.connect_open(|app, files, _| {
        let first_file = files
            .first()
            .and_then(|f| f.path())
            .map(|p| p.to_string_lossy().to_string());
        build_ui(app, first_file);
    });

    app.run();
}

fn register_resources() {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/parch-backup.gresource"));
    let data = glib::Bytes::from_static(bytes);
    let resource = gio::Resource::from_data(&data).expect("valid embedded GResource bundle");
    gio::resources_register(&resource);
}

fn build_ui(app: &libadwaita::Application, initial_archive_path: Option<String>) {
    let builder = gtk4::Builder::from_resource(&ui_path("window"));

    let window: libadwaita::ApplicationWindow = builder.object("window").expect("window");
    window.set_application(Some(app));

    let toast_overlay: libadwaita::ToastOverlay =
        builder.object("toast_overlay").expect("toast_overlay");
    let view_stack: libadwaita::ViewStack = builder.object("view_stack").expect("view_stack");
    let footer_stack: gtk4::Stack = builder.object("footer_stack").expect("footer_stack");
    let wizard_bottom_sheet: libadwaita::BottomSheet = builder
        .object("wizard_bottom_sheet")
        .expect("wizard_bottom_sheet");

    let (tx, rx): (Sender<ProgressEvent>, Receiver<ProgressEvent>) = unbounded();
    let job = JobCoordinator {
        tx,
        running: Rc::new(Cell::new(false)),
        active_job: Rc::new(Cell::new(ActiveJob::Backup)),
        transfer_has_fraction: Rc::new(Cell::new(false)),
        cancel: Arc::new(AtomicBool::new(false)),
        toast_overlay,
    };

    let backup = build_backup_page(&window, &wizard_bottom_sheet, &job);
    let restore = build_restore_page(&window, &view_stack, &job, initial_archive_path.clone());
    let transfer = build_transfer_page(&window, &job);

    let page_backup = view_stack.add_titled(&backup.page, Some("backup"), "Backup");
    page_backup.set_icon_name(Some("document-export-symbolic"));

    let page_restore = view_stack.add_titled(&restore.page, Some("restore"), "Restore");
    page_restore.set_icon_name(Some("document-import-symbolic"));

    let page_transfer = view_stack.add_titled(&transfer.page, Some("transfer"), "Transfer");
    page_transfer.set_icon_name(Some("network-transmit-receive-symbolic"));

    footer_stack.add_named(&backup.dock, Some("backup"));
    footer_stack.add_named(&restore.dock, Some("restore"));
    footer_stack.add_named(&transfer.dock, Some("transfer"));

    if initial_archive_path.is_some() {
        view_stack.set_visible_child_name("restore");
    }
    if let Some(name) = view_stack.visible_child_name() {
        footer_stack.set_visible_child_name(&name);
    }
    let footer_for_notify = footer_stack.clone();
    view_stack.connect_visible_child_name_notify(move |stack| {
        if let Some(name) = stack.visible_child_name() {
            footer_for_notify.set_visible_child_name(&name);
        }
    });

    let all_job_buttons = vec![
        backup.start_btn.clone(),
        restore.preview_btn.clone(),
        restore.start_btn.clone(),
        transfer.start_btn.clone(),
    ];
    backup.wire_start(all_job_buttons.clone(), backup.cancel_btn.clone());
    restore.wire_actions(all_job_buttons.clone(), restore.cancel_btn.clone());
    transfer.wire_start(all_job_buttons.clone(), transfer.cancel_btn.clone());

    for btn in [&backup.cancel_btn, &restore.cancel_btn, &transfer.cancel_btn] {
        let cancel = Arc::clone(&job.cancel);
        btn.connect_clicked(move |button| {
            cancel.store(true, Ordering::Relaxed);
            button.set_sensitive(false);
        });
    }

    register_window_actions(&window, &view_stack, &restore);
    poll_progress_events(&window, rx, job, backup, restore, transfer, all_job_buttons);

    let esc_controller = gtk4::EventControllerKey::new();
    let wiz_for_esc = wizard_bottom_sheet.downgrade();
    esc_controller.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(sheet) = wiz_for_esc.upgrade() {
                if sheet.is_open() {
                    sheet.set_open(false);
                    return glib::Propagation::Stop;
                }
            }
        }
        glib::Propagation::Proceed
    });
    window.add_controller(esc_controller);

    window.present();
}

fn register_window_actions(
    window: &libadwaita::ApplicationWindow,
    view_stack: &libadwaita::ViewStack,
    restore: &super::restore::RestoreHandles,
) {
    let style_manager = libadwaita::StyleManager::default();
    let color_action = gio::SimpleAction::new_stateful(
        "color-scheme",
        Some(glib::VariantTy::STRING),
        &"default".to_variant(),
    );
    color_action.connect_activate(move |action, param| {
        let Some(value) = param.and_then(|v| v.str()) else {
            return;
        };
        let scheme = match value {
            "light" => libadwaita::ColorScheme::ForceLight,
            "dark" => libadwaita::ColorScheme::ForceDark,
            _ => libadwaita::ColorScheme::Default,
        };
        style_manager.set_color_scheme(scheme);
        action.set_state(&value.to_variant());
    });
    window.add_action(&color_action);

    let stack = view_stack.clone();
    let switch_tab = gio::SimpleAction::new("switch-tab", Some(glib::VariantTy::STRING));
    switch_tab.connect_activate(move |_, param| {
        if let Some(name) = param.and_then(|v| v.str()) {
            stack.set_visible_child_name(name);
        }
    });
    window.add_action(&switch_tab);

    let stack_for_open = view_stack.clone();
    let archive_btn = restore.archive_btn.clone();
    let open_archive = gio::SimpleAction::new("open-archive", None);
    open_archive.connect_activate(move |_, _| {
        stack_for_open.set_visible_child_name("restore");
        archive_btn.emit_clicked();
    });
    window.add_action(&open_archive);

    let refresh_btn = restore.refresh_btn.clone();
    let refresh_recent = gio::SimpleAction::new("refresh-recent", None);
    refresh_recent.connect_activate(move |_, _| {
        refresh_btn.emit_clicked();
    });
    window.add_action(&refresh_recent);

    let win_weak = window.downgrade();
    let show_shortcuts = gio::SimpleAction::new("show-shortcuts", None);
    show_shortcuts.connect_activate(move |_, _| {
        if let Some(win) = win_weak.upgrade() {
            let builder = gtk4::Builder::from_resource(&ui_path("shortcuts"));
            let dialog: libadwaita::Dialog =
                builder.object("shortcuts_dialog").expect("shortcuts_dialog");
            dialog.present(Some(&win));
        }
    });
    window.add_action(&show_shortcuts);

    let win_weak = window.downgrade();
    let about_action = gio::SimpleAction::new("about", None);
    about_action.connect_activate(move |_, _| {
        if let Some(win) = win_weak.upgrade() {
            let about = libadwaita::AboutDialog::builder()
                .application_name("Parch Backup")
                .application_icon(APP_ID)
                .developer_name("Parch Linux Team")
                .version(env!("CARGO_PKG_VERSION"))
                .copyright("© 2026 Parch Linux Project")
                .website("https://parchlinux.com")
                .issue_url("https://github.com/parchlinux/parch-backup/issues")
                .comments("Back up, restore, and transfer files, packages, keys, and Wi-Fi profiles")
                .license_type(gtk4::License::Gpl30)
                .build();
            about.present(Some(&win));
        }
    });
    window.add_action(&about_action);

    let win_weak = window.downgrade();
    let quit_action = gio::SimpleAction::new("quit", None);
    quit_action.connect_activate(move |_, _| {
        if let Some(win) = win_weak.upgrade() {
            win.close();
        }
    });
    window.add_action(&quit_action);
}

fn poll_progress_events(
    window: &libadwaita::ApplicationWindow,
    rx: Receiver<ProgressEvent>,
    job: JobCoordinator,
    backup: super::backup::BackupHandles,
    restore: super::restore::RestoreHandles,
    transfer: super::transfer::TransferHandles,
    all_job_buttons: Vec<gtk4::Button>,
) {
    let win_weak = window.downgrade();
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Some(window) = win_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };

        let active = job.active_job.get();
        let (bar, label) = match active {
            ActiveJob::Backup => (&backup.progress, &backup.status),
            ActiveJob::Restore => (&restore.progress, &restore.status),
            ActiveJob::Transfer => (&transfer.progress, &transfer.status),
        };

        if job.running.get() && !(active == ActiveJob::Transfer && job.transfer_has_fraction.get())
        {
            bar.pulse();
        }

        while let Ok(event) = rx.try_recv() {
            match event {
                ProgressEvent::PhaseChanged(phase) => {
                    let text = match phase {
                        BackupPhase::Scanning => "Checking backup settings",
                        BackupPhase::Networks => "Saving Wi-Fi profiles",
                        BackupPhase::Packages => "Reading installed packages",
                        BackupPhase::Flatpaks => "Reading installed Flatpaks",
                        BackupPhase::Home => "Saving home files",
                        BackupPhase::Keys => "Saving SSH and GPG keys",
                        BackupPhase::Compressing => "Writing backup archive",
                        BackupPhase::Encrypting => "Encrypting backup archive",
                        BackupPhase::Restoring => "Checking archive contents",
                        BackupPhase::ApplyingRestore => "Restoring files and settings",
                        BackupPhase::Transferring => "Transferring archive over SSH",
                        BackupPhase::Done => "Finished",
                    };
                    label.set_text(text);
                }
                ProgressEvent::FileProgress { file_name, .. } => {
                    label.set_text(&format!("Checking {file_name}"));
                }
                ProgressEvent::TransferProgress { fraction, detail } => {
                    if let Some(f) = fraction {
                        job.transfer_has_fraction.set(true);
                        bar.set_fraction(f);
                    }
                    label.set_text(&detail);
                }
                ProgressEvent::Preview { summary, paths } => {
                    show_backup_preview(&window, &summary, &paths);
                }
                ProgressEvent::Warning(warning) => {
                    label.remove_css_class("error");
                    label.add_css_class("warning");
                    label.set_text(&format!("Warning: {warning}"));
                }
                ProgressEvent::StatusMessage(message) => {
                    if message.contains("with warnings:") {
                        label.remove_css_class("error");
                        label.add_css_class("warning");
                    } else {
                        label.remove_css_class("warning");
                    }
                    label.set_text(&message);
                }
                ProgressEvent::Completed => {
                    bar.set_fraction(1.0);
                    job.running.set(false);
                    backup.cancel_btn.set_visible(false);
                    restore.cancel_btn.set_visible(false);
                    transfer.cancel_btn.set_visible(false);
                    for button in &all_job_buttons {
                        button.set_sensitive(true);
                        button.set_visible(true);
                    }
                    let has_warning = label.has_css_class("warning");
                    match active {
                        ActiveJob::Backup => {
                            restore.refresh_recent();
                            job.show_toast("Backup created");
                        }
                        ActiveJob::Restore => {
                            job.show_toast(if has_warning {
                                "Restore finished with warnings"
                            } else {
                                "Operation finished"
                            });
                        }
                        ActiveJob::Transfer => {
                            restore.refresh_recent();
                            job.show_toast("Transfer finished");
                        }
                    }
                }
                ProgressEvent::Error(error) => {
                    label.remove_css_class("warning");
                    label.set_text(&error);
                    label.add_css_class("error");
                    bar.set_fraction(0.0);
                    job.running.set(false);
                    backup.cancel_btn.set_visible(false);
                    restore.cancel_btn.set_visible(false);
                    transfer.cancel_btn.set_visible(false);
                    for button in &all_job_buttons {
                        button.set_sensitive(true);
                        button.set_visible(true);
                    }
                }
                _ => {}
            }
        }

        glib::ControlFlow::Continue
    });
}
