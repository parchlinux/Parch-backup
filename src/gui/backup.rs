use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use gtk4::gio;
use gtk4::prelude::*;
use libadwaita::prelude::*;

use parch_backup::backup;
use parch_backup::cli::BackupArgs;
use parch_backup::packages;
use parch_backup::utils;

use super::app::{ui_path, JobCoordinator};
use super::selection_sheet::open_selection_sheet;

pub(super) struct BackupHandles {
    pub page: libadwaita::PreferencesPage,
    pub dock: gtk4::Box,
    pub progress: gtk4::ProgressBar,
    pub status: gtk4::Label,
    pub start_btn: gtk4::Button,
    pub cancel_btn: gtk4::Button,
    status_panel: gtk4::Box,
    switch_apps: libadwaita::SwitchRow,
    switch_home: libadwaita::SwitchRow,
    switch_flatpak: libadwaita::SwitchRow,
    switch_keys: libadwaita::SwitchRow,
    switch_networks: libadwaita::SwitchRow,
    encrypt_switch: libadwaita::SwitchRow,
    password_entry: libadwaita::PasswordEntryRow,
    exclude_entry: libadwaita::EntryRow,
    selected_dest: Rc<RefCell<String>>,
    selected_home_includes: Rc<RefCell<Vec<String>>>,
    job: JobCoordinator,
}

impl BackupHandles {
    pub fn wire_start(&self, all_job_buttons: Vec<gtk4::Button>, cancel_btn: gtk4::Button) {
        let job = self.job.clone();
        let status_panel = self.status_panel.clone();
        let status = self.status.clone();
        let progress = self.progress.clone();
        let switch_apps = self.switch_apps.clone();
        let switch_home = self.switch_home.clone();
        let switch_flatpak = self.switch_flatpak.clone();
        let switch_keys = self.switch_keys.clone();
        let switch_networks = self.switch_networks.clone();
        let encrypt_switch = self.encrypt_switch.clone();
        let password_entry = self.password_entry.clone();
        let exclude_entry = self.exclude_entry.clone();
        let selected_dest = Rc::clone(&self.selected_dest);
        let selected_home_includes = Rc::clone(&self.selected_home_includes);

        self.start_btn.connect_clicked(move |_| {
            let encrypt = encrypt_switch.is_active();
            let password = password_entry.text().to_string();
            let args = BackupArgs {
                archive_path: Some(selected_dest.borrow().clone()),
                apps: switch_apps.is_active(),
                home: switch_home.is_active(),
                include_dir: selected_home_includes.borrow().clone(),
                exclude_dir: exclude_entry
                    .text()
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
                flatpak: switch_flatpak.is_active(),
                keys: switch_keys.is_active(),
                networks: switch_networks.is_active(),
                encrypt,
                encrypt_key: encrypt.then_some(password),
            };

            status_panel.set_visible(true);
            status.remove_css_class("error");
            status.remove_css_class("warning");

            if ![args.apps, args.home, args.flatpak, args.keys, args.networks]
                .into_iter()
                .any(|s| s)
            {
                status.set_text("Select at least one item to back up");
                status.add_css_class("error");
                return;
            }
            if args.encrypt_key.as_deref() == Some("") {
                status.set_text("Enter a backup password");
                status.add_css_class("error");
                return;
            }

            job.cancel.store(false, Ordering::Relaxed);
            cancel_btn.set_sensitive(true);
            cancel_btn.set_visible(true);
            job.set_active_job(super::app::ActiveJob::Backup);
            job.running.set(true);
            progress.set_fraction(0.0);
            status.set_text("Preparing backup");
            for btn in &all_job_buttons {
                btn.set_sensitive(false);
            }

            let tx = job.tx.clone();
            let cancel = Arc::clone(&job.cancel);
            thread::spawn(move || {
                let _ = backup::backup_with_cancel(&args, Some(&tx), &cancel);
            });
        });
    }
}

pub(super) fn build_backup_page(
    window: &libadwaita::ApplicationWindow,
    wizard_sheet: &libadwaita::BottomSheet,
    job: &JobCoordinator,
) -> BackupHandles {
    let builder = gtk4::Builder::from_resource(&ui_path("backup_page"));

    let page: libadwaita::PreferencesPage = builder.object("backup_page").expect("backup_page");
    let dock: gtk4::Box = builder.object("backup_dock").expect("backup_dock");
    let status_panel: gtk4::Box = builder
        .object("backup_status_panel")
        .expect("backup_status_panel");
    let progress: gtk4::ProgressBar = builder.object("backup_progress").expect("backup_progress");
    let status: gtk4::Label = builder.object("backup_status").expect("backup_status");
    let start_btn: gtk4::Button = builder
        .object("start_backup_btn")
        .expect("start_backup_btn");
    let cancel_btn: gtk4::Button = builder
        .object("cancel_backup_btn")
        .expect("cancel_backup_btn");

    let switch_apps: libadwaita::SwitchRow = builder.object("switch_apps").expect("switch_apps");
    let switch_home: libadwaita::SwitchRow = builder.object("switch_home").expect("switch_home");
    let home_wizard_btn: gtk4::Button =
        builder.object("home_wizard_btn").expect("home_wizard_btn");
    let switch_flatpak: libadwaita::SwitchRow =
        builder.object("switch_flatpak").expect("switch_flatpak");
    let switch_keys: libadwaita::SwitchRow = builder.object("switch_keys").expect("switch_keys");
    let switch_networks: libadwaita::SwitchRow =
        builder.object("switch_networks").expect("switch_networks");

    let dest_row: libadwaita::ActionRow = builder.object("dest_row").expect("dest_row");
    let dest_button: gtk4::Button = builder.object("dest_button").expect("dest_button");
    let open_dest_btn: gtk4::Button = builder.object("open_dest_btn").expect("open_dest_btn");
    let encrypt_switch: libadwaita::SwitchRow =
        builder.object("encrypt_switch").expect("encrypt_switch");
    let password_entry: libadwaita::PasswordEntryRow =
        builder.object("password_entry").expect("password_entry");
    let exclude_entry: libadwaita::EntryRow =
        builder.object("exclude_entry").expect("exclude_entry");

    // Initialize dynamic defaults based on the current machine.
    switch_flatpak.set_active(packages::is_flatpak_installed());
    let has_keys = std::env::var_os("HOME")
        .map(PathBuf::from)
        .is_some_and(|h| h.join(".ssh").is_dir() || h.join(".gnupg").is_dir());
    switch_keys.set_active(has_keys);

    let selected_home_includes = Rc::new(RefCell::new(Vec::<String>::new()));
    let selected_dest = Rc::new(RefCell::new("~/Backups".to_string()));

    // Home folder selection sheet.
    let win_weak = window.downgrade();
    let includes = Rc::clone(&selected_home_includes);
    let home_row = switch_home.clone();
    let sheet = wizard_sheet.clone();
    home_wizard_btn.connect_clicked(move |_| {
        if let Some(win) = win_weak.upgrade() {
            open_selection_sheet(
                &win,
                Rc::clone(&includes),
                home_row.clone().upcast::<libadwaita::ActionRow>(),
                &sheet,
                true,
            );
        }
    });

    // Destination folder chooser.
    let win_weak = window.downgrade();
    let dest_cell = Rc::clone(&selected_dest);
    let dest_row_clone = dest_row.clone();
    dest_button.connect_clicked(move |_| {
        let Some(window) = win_weak.upgrade() else {
            return;
        };
        let dialog = gtk4::FileDialog::builder()
            .title("Select Backup Destination")
            .build();
        let row = dest_row_clone.clone();
        let cell = Rc::clone(&dest_cell);
        dialog.select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Ok(folder) = result {
                if let Some(path_str) = folder.path().and_then(|p| p.to_str().map(str::to_owned)) {
                    row.set_subtitle(&path_str);
                    *cell.borrow_mut() = path_str;
                }
            }
        });
    });

    // Open destination folder in the file manager.
    let dest_for_open = Rc::clone(&selected_dest);
    let job_for_open = job.clone();
    open_dest_btn.connect_clicked(move |_| {
        let path = utils::expand_user_path(&dest_for_open.borrow());
        if let Err(err) = std::fs::create_dir_all(&path) {
            job_for_open.show_toast(&format!("Could not open folder: {err}"));
            return;
        }
        let file = gio::File::for_path(&path);
        if let Err(err) = gio::AppInfo::launch_default_for_uri(
            &file.uri(),
            gio::AppLaunchContext::NONE,
        ) {
            job_for_open.show_toast(&format!("Could not open folder: {err}"));
        }
    });

    // Show/hide password entry with encryption switch.
    let pwd = password_entry.clone();
    encrypt_switch.connect_active_notify(move |sw| {
        pwd.set_visible(sw.is_active());
    });

    BackupHandles {
        page,
        dock,
        progress,
        status,
        start_btn,
        cancel_btn,
        status_panel,
        switch_apps,
        switch_home,
        switch_flatpak,
        switch_keys,
        switch_networks,
        encrypt_switch,
        password_entry,
        exclude_entry,
        selected_dest,
        selected_home_includes,
        job: job.clone(),
    }
}
