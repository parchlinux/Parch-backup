#![allow(deprecated)]

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;

use clap::Parser;
use crossbeam_channel::{unbounded, Receiver, Sender};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita::prelude::*;
use vte4::prelude::*;

use parch_backup::beam::run::{run_receive_with_ui, run_send_with_ui};
use parch_backup::beam::ui::UiBridge;
use parch_backup::cli::{BackupArgs, BeamAction, Cli, Commands, RestoreArgs};
use parch_backup::events::{BackupPhase, ProgressEvent};

/// Events the beam child reports back to the GUI over the UI socket.
enum BeamUiEvent {
    /// The child is waiting for the user to confirm an SAS pairing.
    Pair {
        sas: String,
        host: String,
        reply: Sender<bool>,
    },
    /// The child finished receiving an archive.
    Received { path: String },
}

/// State the beam flow needs to spawn the child: the sheet to reveal, the UI
/// socket sender, and the archive password.
struct BeamTransferCtx {
    bottom_sheet: libadwaita::BottomSheet,
    ui_tx: Sender<BeamUiEvent>,
    password: Option<String>,
    start: gtk4::Button,
    status: gtk4::Label,
    running: Rc<Cell<bool>>,
    cancel: gtk4::Button,
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--gui-child") {
        run_cli_child();
        return;
    }

    let app = libadwaita::Application::builder()
        .application_id("com.parchlinux.backup")
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_startup(|_| {
        if let Some(display) = gdk::Display::default() {
            let icon_theme = gtk4::IconTheme::for_display(&display);
            icon_theme.add_search_path("data/icons/hicolor/scalable/apps");
            icon_theme.add_search_path("assets");
            icon_theme.add_search_path("/usr/share/icons/hicolor/scalable/apps");
        }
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

/// Dispatches `parch-backup-gui --gui-child <cli args>` to the shared CLI
/// handlers. The GUI spawns itself with this marker so ParchBeam runs inside
/// a PTY owned by the VTE terminal, without needing a separate launcher
/// binary or a preinstalled `parch-backup` on PATH.
fn run_cli_child() {
    let args = std::iter::once(std::ffi::OsString::from("parch-backup"))
        .chain(std::env::args_os().skip(2));
    let cli = Cli::parse_from(args);
    let result = UiBridge::connect_for_gui().and_then(|(bridge, password)| match cli.command {
        Commands::Beam(beam_args) => match beam_args.action {
            BeamAction::Send(mut args) => {
                args.password = password;
                run_send_with_ui(&args, bridge)
            }
            BeamAction::Receive(mut args) => {
                args.password = password;
                run_receive_with_ui(&args, bridge)
            }
        },
        _ => Err(std::io::Error::other("Invalid transfer command")),
    });
    if let Err(e) = result {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
}

fn show_about_dialog(parent: &libadwaita::ApplicationWindow) {
    let about = libadwaita::AboutWindow::builder()
        .transient_for(parent)
        .application_name("Parch Backup")
        .application_icon("com.parchlinux.backup")
        .developer_name("Parch Linux Team")
        .version("0.1.0")
        .copyright("© 2026 Parch Linux Project")
        .website("https://parchlinux.com")
        .issue_url("https://github.com/parchlinux/parch-backup/issues")
        .comments("Back up and restore your files and settings")
        .license_type(gtk4::License::Gpl30)
        .build();

    about.present();
}

struct PresetItem {
    name: &'static str,
    path: &'static str,
    icon: &'static str,
    subtitle: &'static str,
}

fn open_wizard_sheet(
    window: &libadwaita::ApplicationWindow,
    target_cell: Rc<RefCell<Vec<String>>>,
    target_row: libadwaita::ActionRow,
    wizard_sheet: &libadwaita::BottomSheet,
    home_only: bool,
) {
    let sheet_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    sheet_box.set_size_request(340, 500);

    let sheet_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    sheet_header.add_css_class("toolbar");
    sheet_header.set_margin_start(12);
    sheet_header.set_margin_end(12);
    sheet_header.set_margin_top(8);
    sheet_header.set_margin_bottom(8);

    let sheet_title = gtk4::Label::new(Some("Choose files and folders"));
    sheet_title.add_css_class("heading");
    sheet_title.set_halign(gtk4::Align::Start);
    sheet_title.set_hexpand(true);

    let apply_btn = gtk4::Button::builder().label("Apply").build();
    apply_btn.add_css_class("suggested-action");

    let close_btn = gtk4::Button::builder()
        .icon_name("window-close-symbolic")
        .build();
    close_btn.set_tooltip_text(Some("Close file selection"));

    sheet_header.append(&sheet_title);
    sheet_header.append(&apply_btn);
    sheet_header.append(&close_btn);

    sheet_box.append(&sheet_header);

    let page = libadwaita::PreferencesPage::new();
    let group = libadwaita::PreferencesGroup::new();
    group.set_title("Home folders");

    let presets = [
        PresetItem {
            name: "Documents",
            path: "Documents",
            icon: "folder-documents-symbolic",
            subtitle: "User documents and text files",
        },
        PresetItem {
            name: "Pictures",
            path: "Pictures",
            icon: "folder-pictures-symbolic",
            subtitle: "Photos and image files",
        },
        PresetItem {
            name: "Music",
            path: "Music",
            icon: "folder-music-symbolic",
            subtitle: "Audio tracks and music collections",
        },
        PresetItem {
            name: "Videos",
            path: "Videos",
            icon: "folder-videos-symbolic",
            subtitle: "Video files and recordings",
        },
        PresetItem {
            name: "Desktop",
            path: "Desktop",
            icon: "user-desktop-symbolic",
            subtitle: "Files on your desktop",
        },
        PresetItem {
            name: "Downloads",
            path: "Downloads",
            icon: "folder-download-symbolic",
            subtitle: "Downloaded files",
        },
        PresetItem {
            name: "App Configs (.config)",
            path: ".config",
            icon: "preferences-system-symbolic",
            subtitle: "User application configuration directory",
        },
        PresetItem {
            name: "SSH Keys (.ssh)",
            path: ".ssh",
            icon: "security-high-symbolic",
            subtitle: "SSH configuration and key pairs",
        },
        PresetItem {
            name: "GPG Keys (.gnupg)",
            path: ".gnupg",
            icon: "emblem-system-symbolic",
            subtitle: "GPG keyrings and trust DB",
        },
        PresetItem {
            name: "Local Data (.local)",
            path: ".local",
            icon: "folder-remote-symbolic",
            subtitle: "Local application state data",
        },
    ];

    let current_selected = target_cell.borrow().clone();
    let check_rows: Rc<RefCell<Vec<(String, gtk4::CheckButton)>>> =
        Rc::new(RefCell::new(Vec::new()));

    let home = std::env::var_os("HOME").map(PathBuf::from);
    for item in presets {
        if !home
            .as_ref()
            .is_some_and(|home| home.join(item.path).exists())
        {
            continue;
        }
        let is_active = current_selected.iter().any(|path| path == item.path);

        let row = libadwaita::ActionRow::builder()
            .title(item.name)
            .subtitle(item.subtitle)
            .build();
        row.set_icon_name(Some(item.icon));

        let check = gtk4::CheckButton::builder()
            .active(is_active)
            .valign(gtk4::Align::Center)
            .build();

        row.add_suffix(&check);
        row.set_activatable_widget(Some(&check));
        group.add(&row);

        check_rows.borrow_mut().push((item.path.to_string(), check));
    }

    let custom_group = libadwaita::PreferencesGroup::new();
    let selection_error = gtk4::Label::new(None);
    selection_error.set_wrap(true);
    selection_error.add_css_class("error");
    custom_group.set_title("Custom Files &amp; Folders");
    custom_group.set_description(Some("Browse and add custom paths from anywhere on disk"));

    let add_custom_row = libadwaita::ActionRow::builder()
        .title("Custom paths")
        .build();
    let add_custom_btn = gtk4::Button::builder()
        .label("Choose file")
        .valign(gtk4::Align::Center)
        .build();
    add_custom_row.add_suffix(&add_custom_btn);
    custom_group.add(&add_custom_row);

    let folder_button = gtk4::Button::with_label("Add folder");
    folder_button.set_valign(gtk4::Align::Center);
    add_custom_row.add_suffix(&folder_button);
    for (button, folder) in [(add_custom_btn, false), (folder_button, true)] {
        let window = window.downgrade();
        let group = custom_group.clone();
        let rows = Rc::clone(&check_rows);
        let error = selection_error.clone();
        let home = home.clone();
        button.connect_clicked(move |_| {
            let Some(window) = window.upgrade() else {
                return;
            };
            let dialog = gtk4::FileDialog::builder()
                .title(if folder {
                    "Choose a folder"
                } else {
                    "Choose a file"
                })
                .build();
            let rows = Rc::clone(&rows);
            let group = group.clone();
            let home = home.clone();
            let error = error.clone();
            let selected = move |result: Result<gio::File, glib::Error>| {
                let Ok(file) = result else { return };
                let Some(path) = file.path() else {
                    error.set_text("Choose a local file or folder");
                    return;
                };
                let relative = home
                    .as_deref()
                    .and_then(|home| path.strip_prefix(home).ok());
                if home_only && relative.is_none_or(|path| path.as_os_str().is_empty()) {
                    error.set_text("Choose a file or folder inside your home folder");
                    return;
                }
                let Some(path) = relative
                    .filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or(&path)
                    .to_str()
                    .map(str::to_owned)
                else {
                    error.set_text("This filename cannot be used");
                    return;
                };
                error.set_text("");
                if let Some((_, check)) = rows.borrow().iter().find(|(value, _)| value == &path) {
                    check.set_active(true);
                    return;
                }
                add_selection_row(&group, &rows, path);
            };
            if folder {
                dialog.select_folder(Some(&window), gio::Cancellable::NONE, selected);
            } else {
                dialog.open(Some(&window), gio::Cancellable::NONE, selected);
            }
        });
    }
    for path in current_selected {
        if !check_rows.borrow().iter().any(|(value, _)| value == &path) {
            add_selection_row(&custom_group, &check_rows, path);
        }
    }
    custom_group.add(&selection_error);

    page.add(&group);
    page.add(&custom_group);

    let quick_group = libadwaita::PreferencesGroup::new();
    let quick_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    quick_box.set_halign(gtk4::Align::Center);
    quick_box.set_margin_top(10);
    quick_box.set_margin_bottom(10);

    let select_all_btn = gtk4::Button::with_label("Select All");
    let clear_all_btn = gtk4::Button::with_label("Clear All");
    quick_box.append(&select_all_btn);
    quick_box.append(&clear_all_btn);
    quick_group.add(&quick_box);
    page.add(&quick_group);

    let check_rows_all = Rc::clone(&check_rows);
    select_all_btn.connect_clicked(move |_| {
        for (_, check) in check_rows_all.borrow().iter() {
            check.set_active(true);
        }
    });

    let check_rows_clear = Rc::clone(&check_rows);
    clear_all_btn.connect_clicked(move |_| {
        for (_, check) in check_rows_clear.borrow().iter() {
            check.set_active(false);
        }
    });

    let scroll = gtk4::ScrolledWindow::builder()
        .child(&page)
        .vexpand(true)
        .build();
    sheet_box.append(&scroll);

    let sheet_weak_close = wizard_sheet.downgrade();
    close_btn.connect_clicked(move |_| {
        if let Some(sheet) = sheet_weak_close.upgrade() {
            sheet.set_open(false);
        }
    });

    let sheet_weak_apply = wizard_sheet.downgrade();
    let check_rows_apply = Rc::clone(&check_rows);
    let target_cell_apply = Rc::clone(&target_cell);
    let target_row_apply = target_row.clone();

    apply_btn.connect_clicked(move |_| {
        let selected: Vec<String> = check_rows_apply
            .borrow()
            .iter()
            .filter(|(_, check)| check.is_active())
            .map(|(path, _)| path.clone())
            .collect();

        if selected.is_empty() && !home_only {
            selection_error.set_text("Select at least one file or folder");
            return;
        }
        *target_cell_apply.borrow_mut() = selected.clone();
        let subtitle = if selected.is_empty() {
            "All home files".to_string()
        } else {
            format!("{} selected", selected.len())
        };
        target_row_apply.set_subtitle(&subtitle);

        if let Some(sheet) = sheet_weak_apply.upgrade() {
            sheet.set_open(false);
        }
    });

    wizard_sheet.set_sheet(Some(&sheet_box));
    wizard_sheet.set_open(true);
}

fn add_selection_row(
    group: &libadwaita::PreferencesGroup,
    rows: &Rc<RefCell<Vec<(String, gtk4::CheckButton)>>>,
    path: String,
) {
    let row = libadwaita::ActionRow::builder()
        .use_markup(false)
        .title(&path)
        .build();
    let check = gtk4::CheckButton::builder()
        .active(true)
        .valign(gtk4::Align::Center)
        .build();
    row.add_suffix(&check);
    row.set_activatable_widget(Some(&check));
    group.add(&row);
    rows.borrow_mut().push((path, check));
}

fn action_dock() -> (gtk4::Box, gtk4::Box) {
    let dock = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    dock.set_margin_start(20);
    dock.set_margin_end(20);
    dock.set_margin_top(10);
    dock.set_margin_bottom(10);
    let actions = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    actions.set_halign(gtk4::Align::End);
    (dock, actions)
}

fn task_status() -> (gtk4::Box, gtk4::ProgressBar, gtk4::Label) {
    let panel = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    panel.set_margin_top(12);
    panel.set_margin_bottom(12);
    panel.set_visible(false);
    let progress = gtk4::ProgressBar::new();
    let status = gtk4::Label::new(None);
    status.set_wrap(true);
    status.set_selectable(true);
    status.set_xalign(0.0);
    panel.append(&progress);
    panel.append(&status);
    (panel, progress, status)
}

fn update_archive_password(
    path: &str,
    password: &libadwaita::PasswordEntryRow,
    row: &libadwaita::ActionRow,
) {
    password.set_text("");
    match parch_backup::restore::restore::inspect_header(std::path::Path::new(path)) {
        Ok(header) => {
            password.set_visible(header.is_encrypted());
            row.set_subtitle(path);
        }
        Err(error) => {
            password.set_visible(false);
            row.set_subtitle(&format!("Cannot open this backup: {error}"));
        }
    }
}

fn show_backup_preview(window: &libadwaita::ApplicationWindow, summary: &str, paths: &[String]) {
    let title = gtk4::Label::builder()
        .label(summary)
        .wrap(true)
        .xalign(0.0)
        .build();
    let preview = gtk4::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk4::WrapMode::WordChar)
        .build();
    let mut listing = paths.join("\n");
    if paths.len() == 1000 {
        listing.insert_str(0, "Showing the first 1000 file entries\n\n");
    }
    preview.buffer().set_text(&listing);
    let list = gtk4::ScrolledWindow::builder()
        .child(&preview)
        .min_content_height(220)
        .vexpand(true)
        .build();
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    content.append(&title);
    content.append(&list);
    let dialog = libadwaita::AlertDialog::builder()
        .heading("Backup contents")
        .extra_child(&content)
        .build();
    dialog.add_response("close", "Close");
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(window));
}

fn build_ui(app: &libadwaita::Application, initial_archive_path: Option<String>) {
    let window = libadwaita::ApplicationWindow::builder()
        .application(app)
        .title("Parch Backup")
        .default_width(560)
        .default_height(720)
        .width_request(340)
        .height_request(460)
        .build();

    let header_bar = libadwaita::HeaderBar::new();

    let view_switcher_title = libadwaita::ViewSwitcherTitle::new();
    view_switcher_title.set_title("Parch Backup");
    header_bar.set_title_widget(Some(&view_switcher_title));

    // Header Bar Primary Menu (About Section)
    let menu_button = gtk4::MenuButton::new();
    menu_button.set_icon_name("open-menu-symbolic");

    let menu = gio::Menu::new();
    menu.append(Some("About Parch Backup"), Some("win.about"));
    menu_button.set_menu_model(Some(&menu));
    header_bar.pack_end(&menu_button);

    let window_weak_about = window.downgrade();
    let action_about = gio::SimpleAction::new("about", None);
    action_about.connect_activate(move |_, _| {
        if let Some(win) = window_weak_about.upgrade() {
            show_about_dialog(&win);
        }
    });
    window.add_action(&action_about);

    let view_stack = libadwaita::ViewStack::new();

    let (backup_status_panel, backup_progress, backup_status) = task_status();
    let (restore_status_panel, restore_progress, restore_status) = task_status();
    let restore_active = Rc::new(Cell::new(false));
    let job_running = Rc::new(Cell::new(false));
    let cancel_job = Arc::new(AtomicBool::new(false));
    let cancel_backup = gtk4::Button::builder()
        .label("Cancel backup")
        .visible(false)
        .build();
    let cancel_restore = gtk4::Button::builder()
        .label("Cancel restore")
        .visible(false)
        .build();
    for button in [&cancel_backup, &cancel_restore] {
        let cancel = Arc::clone(&cancel_job);
        button.connect_clicked(move |button| {
            cancel.store(true, Ordering::Relaxed);
            button.set_sensitive(false);
        });
    }

    // Selected included home paths
    let selected_home_includes = Rc::new(RefCell::new(Vec::<String>::new()));
    let selected_beam_live_files = Rc::new(RefCell::new(Vec::<String>::new()));

    // Wizard Bottom Sheet
    let wizard_bottom_sheet = libadwaita::BottomSheet::new();
    wizard_bottom_sheet.set_modal(true);
    wizard_bottom_sheet.set_can_close(true);

    // ----------------------------------------------------
    // BACKUP PAGE
    // ----------------------------------------------------
    let backup_page = libadwaita::PreferencesPage::new();

    // Backup Items Group
    let backup_group = libadwaita::PreferencesGroup::new();
    backup_group.set_title("Include in backup");

    let switch_apps = libadwaita::SwitchRow::builder()
        .title("Installed apps")
        .subtitle("Package names")
        .active(true)
        .build();

    let switch_home = libadwaita::SwitchRow::builder()
        .title("Home files")
        .subtitle("All home files")
        .active(true)
        .build();

    let home_wizard_btn = gtk4::Button::builder()
        .label("Select")
        .valign(gtk4::Align::Center)
        .build();
    switch_home.add_suffix(&home_wizard_btn);

    let window_weak_home_wiz = window.downgrade();
    let selected_home_includes_wiz = Rc::clone(&selected_home_includes);
    let switch_home_wiz = switch_home.clone();
    let wizard_sheet_home = wizard_bottom_sheet.clone();
    home_wizard_btn.connect_clicked(move |_| {
        if let Some(win) = window_weak_home_wiz.upgrade() {
            open_wizard_sheet(
                &win,
                Rc::clone(&selected_home_includes_wiz),
                switch_home_wiz.clone().upcast::<libadwaita::ActionRow>(),
                &wizard_sheet_home,
                true,
            );
        }
    });

    let switch_flatpak = libadwaita::SwitchRow::builder()
        .title("Flatpak apps")
        .active(parch_backup::flatpak::flatpak::is_flatpak_installed())
        .build();

    let has_key_folders = std::env::var_os("HOME")
        .map(PathBuf::from)
        .is_some_and(|home| home.join(".ssh").is_dir() || home.join(".gnupg").is_dir());
    let switch_keys = libadwaita::SwitchRow::builder()
        .title("SSH and GPG keys")
        .active(has_key_folders)
        .build();

    let switch_networks = libadwaita::SwitchRow::builder()
        .title("Saved Wi-Fi networks")
        .subtitle("Requires administrator approval")
        .active(false)
        .build();

    backup_group.add(&switch_apps);
    backup_group.add(&switch_home);
    backup_group.add(&switch_flatpak);
    backup_group.add(&switch_keys);
    backup_group.add(&switch_networks);
    backup_page.add(&backup_group);

    // Destination & Security Group
    let storage_group = libadwaita::PreferencesGroup::new();
    storage_group.set_title("Save backup");

    let dest_row = libadwaita::ActionRow::builder()
        .use_markup(false)
        .title("Folder")
        .subtitle("~/Backups")
        .build();

    let dest_button = gtk4::Button::builder()
        .label("Choose")
        .valign(gtk4::Align::Center)
        .build();
    dest_row.add_suffix(&dest_button);

    let selected_dest_path = Rc::new(RefCell::new("~/Backups".to_string()));
    let selected_dest_clone = Rc::clone(&selected_dest_path);
    let dest_row_clone = dest_row.clone();
    let window_weak = window.downgrade();

    dest_button.connect_clicked(move |_| {
        let window = match window_weak.upgrade() {
            Some(w) => w,
            None => return,
        };
        let dialog = gtk4::FileDialog::builder()
            .title("Select Backup Destination")
            .build();
        let dest_row_inner = dest_row_clone.clone();
        let selected_dest_inner = Rc::clone(&selected_dest_clone);
        dialog.select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Ok(folder) = result {
                if let Some(path_str) = folder
                    .path()
                    .and_then(|p| p.to_str().map(|s| s.to_string()))
                {
                    dest_row_inner.set_subtitle(&path_str);
                    *selected_dest_inner.borrow_mut() = path_str;
                }
            }
        });
    });

    let encrypt_switch = libadwaita::SwitchRow::builder()
        .title("Encrypt backup")
        .subtitle("Protect files with a password")
        .active(false)
        .build();

    let password_entry = libadwaita::PasswordEntryRow::builder()
        .title("Backup password")
        .visible(false)
        .build();

    let password_entry_clone = password_entry.clone();
    encrypt_switch.connect_active_notify(move |sw| {
        password_entry_clone.set_visible(sw.is_active());
    });

    let exclude_entry = libadwaita::EntryRow::builder()
        .title("Skip folders, separated by commas")
        .build();

    storage_group.add(&dest_row);
    storage_group.add(&encrypt_switch);
    storage_group.add(&password_entry);
    storage_group.add(&exclude_entry);
    backup_page.add(&storage_group);

    // Backup Action Group
    let (backup_dock, backup_actions) = action_dock();

    let start_backup_btn = gtk4::Button::builder()
        .label("Create backup")
        .halign(gtk4::Align::Center)
        .build();
    start_backup_btn.add_css_class("suggested-action");
    start_backup_btn.add_css_class("pill");

    backup_actions.append(&cancel_backup);
    backup_actions.append(&start_backup_btn);
    backup_dock.append(&backup_status_panel);
    backup_dock.append(&backup_actions);

    let page_backup = view_stack.add_titled(&backup_page, Some("backup"), "Backup");
    page_backup.set_icon_name(Some("document-export-symbolic"));

    // ----------------------------------------------------
    // RESTORE PAGE
    // ----------------------------------------------------
    let restore_page = libadwaita::PreferencesPage::new();

    let restore_group = libadwaita::PreferencesGroup::new();
    restore_group.set_title("Backup to restore");

    let initial_archive = initial_archive_path.clone().unwrap_or_default();
    let archive_row_subtitle = if initial_archive.is_empty() {
        "No file selected".to_string()
    } else {
        initial_archive.clone()
    };

    let archive_row = libadwaita::ActionRow::builder()
        .use_markup(false)
        .title("Backup file")
        .subtitle(&archive_row_subtitle)
        .build();

    let archive_button = gtk4::Button::builder()
        .label("Choose file")
        .valign(gtk4::Align::Center)
        .build();
    archive_row.add_suffix(&archive_button);

    let selected_archive_path = Rc::new(RefCell::new(initial_archive));
    let selected_archive_clone = Rc::clone(&selected_archive_path);
    let archive_row_clone = archive_row.clone();
    let window_weak2 = window.downgrade();

    let decrypt_password_entry = libadwaita::PasswordEntryRow::builder()
        .title("Backup password")
        .visible(false)
        .build();
    if let Some(path) = &initial_archive_path {
        update_archive_password(path, &decrypt_password_entry, &archive_row);
    }
    let password_for_picker = decrypt_password_entry.clone();

    archive_button.connect_clicked(move |_| {
        let window = match window_weak2.upgrade() {
            Some(w) => w,
            None => return,
        };
        let dialog = gtk4::FileDialog::builder()
            .title("Select PBAR Archive")
            .build();

        let filter = gtk4::FileFilter::new();
        filter.add_pattern("*.pbar");
        filter.set_name(Some("Parch Backup Archives (*.pbar)"));

        let filters = gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));

        let archive_row_inner = archive_row_clone.clone();
        let selected_archive_inner = Rc::clone(&selected_archive_clone);
        let password = password_for_picker.clone();

        dialog.open(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path_str) = file.path().and_then(|p| p.to_str().map(|s| s.to_string()))
                {
                    update_archive_password(&path_str, &password, &archive_row_inner);
                    *selected_archive_inner.borrow_mut() = path_str;
                }
            }
        });
    });

    restore_group.add(&archive_row);
    restore_group.add(&decrypt_password_entry);
    restore_page.add(&restore_group);

    let restore_options = libadwaita::PreferencesGroup::builder()
        .title("Restore to")
        .build();
    let restore_target = Rc::new(RefCell::new(None::<String>));
    let restore_target_row = libadwaita::ActionRow::builder()
        .use_markup(false)
        .title("My home folder")
        .subtitle("Includes apps, keys and Wi-Fi profiles")
        .build();
    let restore_folder_btn = gtk4::Button::with_label("Choose folder");
    let restore_home_btn = gtk4::Button::with_label("Use home");
    restore_folder_btn.set_valign(gtk4::Align::Center);
    restore_home_btn.set_valign(gtk4::Align::Center);
    restore_home_btn.set_visible(false);
    restore_target_row.add_suffix(&restore_folder_btn);
    restore_target_row.add_suffix(&restore_home_btn);
    restore_options.add(&restore_target_row);
    {
        let window = window.downgrade();
        let target = Rc::clone(&restore_target);
        let row = restore_target_row.clone();
        let home = restore_home_btn.clone();
        restore_folder_btn.connect_clicked(move |_| {
            let Some(window) = window.upgrade() else {
                return;
            };
            let target = Rc::clone(&target);
            let row = row.clone();
            let home = home.clone();
            gtk4::FileDialog::builder()
                .title("Choose a restore folder")
                .build()
                .select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
                    let Some(path) = result.ok().and_then(|folder| folder.path()) else {
                        return;
                    };
                    row.set_title("Files only");
                    row.set_subtitle(&path.to_string_lossy());
                    *target.borrow_mut() = Some(path.to_string_lossy().into_owned());
                    home.set_visible(true);
                });
        });
        let home_target = Rc::clone(&restore_target);
        restore_home_btn.connect_clicked(move |button| {
            *home_target.borrow_mut() = None;
            restore_target_row.set_title("My home folder");
            restore_target_row.set_subtitle("Includes apps, keys and Wi-Fi profiles");
            button.set_visible(false);
        });
    }
    let replace_files = libadwaita::SwitchRow::builder()
        .title("Replace existing files")
        .build();
    restore_options.add(&replace_files);
    restore_page.add(&restore_options);

    // Restore Action Group
    let (restore_dock, restore_actions) = action_dock();

    let start_restore_btn = gtk4::Button::builder()
        .label("Restore backup")
        .halign(gtk4::Align::Center)
        .build();
    start_restore_btn.add_css_class("suggested-action");
    start_restore_btn.add_css_class("pill");

    let preview_btn = gtk4::Button::with_label("Check backup");
    preview_btn.add_css_class("pill");
    restore_actions.append(&cancel_restore);
    restore_actions.append(&preview_btn);
    restore_actions.append(&start_restore_btn);
    restore_dock.append(&restore_status_panel);
    restore_dock.append(&restore_actions);

    let page_restore = view_stack.add_titled(&restore_page, Some("restore"), "Restore");
    page_restore.set_icon_name(Some("document-import-symbolic"));

    // ----------------------------------------------------
    // BEAM PAGE
    // ----------------------------------------------------
    let beam_page = libadwaita::PreferencesPage::new();

    // Transfer mode
    let mode_group = libadwaita::PreferencesGroup::new();
    mode_group.set_title("Transfer direction");

    let mode_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    mode_box.set_halign(gtk4::Align::Center);
    mode_box.add_css_class("linked");

    let send_toggle = gtk4::ToggleButton::builder()
        .label("Send")
        .active(true)
        .build();
    let recv_toggle = gtk4::ToggleButton::builder().label("Receive").build();
    recv_toggle.set_group(Some(&send_toggle));
    mode_box.append(&send_toggle);
    mode_box.append(&recv_toggle);
    mode_group.add(&mode_box);
    beam_page.add(&mode_group);

    // Sender controls (old PC)
    let beam_send_group = libadwaita::PreferencesGroup::new();
    beam_send_group.set_title("Send from this PC");

    let beam_archive_row = libadwaita::ActionRow::builder()
        .use_markup(false)
        .title("Backup file")
        .subtitle("No file selected")
        .build();
    let beam_archive_button = gtk4::Button::builder()
        .label("Choose file")
        .valign(gtk4::Align::Center)
        .build();
    beam_archive_row.add_suffix(&beam_archive_button);

    let beam_send_password = libadwaita::PasswordEntryRow::builder()
        .title("Password, if protected")
        .build();

    let beam_port_row = libadwaita::EntryRow::builder()
        .title("Port")
        .text("43331")
        .build();

    let beam_live_switch = libadwaita::SwitchRow::builder()
        .title("Send files or folders")
        .subtitle("Creates a backup to send")
        .active(false)
        .build();

    let beam_wizard_button = gtk4::Button::builder()
        .label("Select")
        .valign(gtk4::Align::Center)
        .build();
    beam_live_switch.add_suffix(&beam_wizard_button);

    let window_weak_beam_wiz = window.downgrade();
    let selected_beam_live_files_wiz = Rc::clone(&selected_beam_live_files);
    let beam_live_switch_wiz = beam_live_switch.clone();
    let wizard_sheet_beam = wizard_bottom_sheet.clone();
    beam_wizard_button.connect_clicked(move |_| {
        beam_live_switch_wiz.set_active(true);
        if let Some(win) = window_weak_beam_wiz.upgrade() {
            open_wizard_sheet(
                &win,
                Rc::clone(&selected_beam_live_files_wiz),
                beam_live_switch_wiz
                    .clone()
                    .upcast::<libadwaita::ActionRow>(),
                &wizard_sheet_beam,
                false,
            );
        }
    });

    let archive_row_visibility = beam_archive_row.clone();
    beam_live_switch.connect_active_notify(move |sw| {
        archive_row_visibility.set_visible(!sw.is_active());
    });

    beam_send_group.add(&beam_live_switch);
    beam_send_group.add(&beam_archive_row);
    beam_send_group.add(&beam_send_password);
    beam_send_group.add(&beam_port_row);
    beam_page.add(&beam_send_group);

    // Receiver controls (new PC)
    let beam_recv_group = libadwaita::PreferencesGroup::new();
    beam_recv_group.set_title("Receive on this PC");

    beam_recv_group.set_visible(false);

    let beam_dest_row = libadwaita::ActionRow::builder()
        .use_markup(false)
        .title("Folder")
        .subtitle("~/Backups")
        .build();
    let beam_dest_button = gtk4::Button::builder()
        .label("Choose")
        .valign(gtk4::Align::Center)
        .build();
    beam_dest_row.add_suffix(&beam_dest_button);

    let beam_recv_password = libadwaita::PasswordEntryRow::builder()
        .title("Password, if protected")
        .build();

    let beam_peer_row = libadwaita::EntryRow::builder()
        .title("Sender address, optional")
        .build();

    beam_recv_group.add(&beam_dest_row);
    beam_recv_group.add(&beam_recv_password);
    beam_recv_group.add(&beam_peer_row);
    beam_page.add(&beam_recv_group);

    // Beam action
    let (beam_dock, beam_actions) = action_dock();

    let beam_status = gtk4::Label::new(None);
    beam_status.set_wrap(true);
    beam_status.set_selectable(true);
    beam_status.set_xalign(0.0);
    beam_status.set_margin_bottom(6);
    beam_status.set_visible(false);
    beam_status.connect_label_notify(|label| label.set_visible(!label.label().is_empty()));
    let show_beam_log = gtk4::Button::builder()
        .label("Transfer log")
        .visible(false)
        .build();
    let start_beam_btn = gtk4::Button::builder()
        .label("Send backup")
        .halign(gtk4::Align::Center)
        .build();
    start_beam_btn.add_css_class("suggested-action");
    start_beam_btn.add_css_class("pill");

    beam_actions.append(&show_beam_log);
    beam_actions.append(&start_beam_btn);
    beam_dock.append(&beam_status);
    beam_dock.append(&beam_actions);

    let page_beam = view_stack.add_titled(&beam_page, Some("beam"), "Beam");
    page_beam.set_icon_name(Some("send-to-symbolic"));

    // Beam mode toggling: show/hide the matching control group.
    {
        let send_group = beam_send_group.clone();
        let recv_group = beam_recv_group.clone();
        let beam_action = start_beam_btn.clone();
        send_toggle.connect_toggled(move |t| {
            let is_send = t.is_active();
            send_group.set_visible(is_send);
            recv_group.set_visible(!is_send);
            beam_action.set_label(if is_send {
                "Send backup"
            } else {
                "Receive backup"
            });
        });
    }

    let selected_beam_archive = Rc::new(RefCell::new(String::new()));
    let selected_beam_dest = Rc::new(RefCell::new("~/Backups".to_string()));
    let beam_mode_send = Rc::new(RefCell::new(true));

    let beam_mode_send_clone = Rc::clone(&beam_mode_send);
    send_toggle.connect_toggled(move |t| *beam_mode_send_clone.borrow_mut() = t.is_active());

    let beam_archive_clone = Rc::clone(&selected_beam_archive);
    let beam_archive_row_clone = beam_archive_row.clone();
    let window_weak_beam_archive = window.downgrade();
    beam_archive_button.connect_clicked(move |_| {
        let window = match window_weak_beam_archive.upgrade() {
            Some(w) => w,
            None => return,
        };
        let dialog = gtk4::FileDialog::builder()
            .title("Select Archive to Send")
            .build();
        let filter = gtk4::FileFilter::new();
        filter.add_pattern("*.pbar");
        filter.set_name(Some("Parch Backup Archives (*.pbar)"));
        let filters = gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));

        let row_clone = beam_archive_row_clone.clone();
        let path_cell = Rc::clone(&beam_archive_clone);
        dialog.open(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path_str) = file.path().and_then(|p| p.to_str().map(|s| s.to_string()))
                {
                    row_clone.set_subtitle(&path_str);
                    *path_cell.borrow_mut() = path_str;
                }
            }
        });
    });

    let beam_dest_clone = Rc::clone(&selected_beam_dest);
    let beam_dest_row_clone = beam_dest_row.clone();
    let window_weak_beam_dest = window.downgrade();
    beam_dest_button.connect_clicked(move |_| {
        let window = match window_weak_beam_dest.upgrade() {
            Some(w) => w,
            None => return,
        };
        let dialog = gtk4::FileDialog::builder()
            .title("Select Receive Destination")
            .build();
        let row_clone = beam_dest_row_clone.clone();
        let path_cell = Rc::clone(&beam_dest_clone);
        dialog.select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Ok(folder) = result {
                if let Some(path_str) = folder
                    .path()
                    .and_then(|p| p.to_str().map(|s| s.to_string()))
                {
                    row_clone.set_subtitle(&path_str);
                    *path_cell.borrow_mut() = path_str;
                }
            }
        });
    });

    view_switcher_title.set_stack(Some(&view_stack));

    if initial_archive_path.is_some() {
        view_stack.set_visible_child_name("restore");
    }

    // Bottom View Switcher Bar for Mobile / Narrow form factors
    let view_switcher_bar = libadwaita::ViewSwitcherBar::new();
    view_switcher_bar.set_stack(Some(&view_stack));

    view_switcher_title
        .bind_property("title-visible", &view_switcher_bar, "reveal")
        .sync_create()
        .build();

    let footer = gtk4::Stack::new();
    footer.set_vhomogeneous(false);
    footer.set_hhomogeneous(false);
    footer.add_named(&backup_dock, Some("backup"));
    footer.add_named(&restore_dock, Some("restore"));
    footer.add_named(&beam_dock, Some("beam"));
    if let Some(page) = view_stack.visible_child_name() {
        footer.set_visible_child_name(&page);
    }
    let footer_stack = footer.clone();
    view_stack.connect_visible_child_name_notify(move |stack| {
        if let Some(page) = stack.visible_child_name() {
            footer_stack.set_visible_child_name(&page);
        }
    });

    let main_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    main_content.append(&header_bar);

    view_stack.set_vexpand(true);
    main_content.append(&view_stack);
    main_content.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));
    main_content.append(&footer);
    main_content.append(&view_switcher_bar);

    wizard_bottom_sheet.set_content(Some(&main_content));

    // VTE terminal hosted in an AdwBottomSheet; beam transfers run inside it.
    let beam_terminal = vte4::Terminal::new();
    beam_terminal.set_scrollback_lines(10000);
    beam_terminal.set_input_enabled(true);
    beam_terminal.set_hexpand(true);
    beam_terminal.set_vexpand(true);

    let sheet_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    sheet_box.set_size_request(320, 300);

    let sheet_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    sheet_header.add_css_class("toolbar");
    sheet_header.set_margin_start(12);
    sheet_header.set_margin_end(12);
    sheet_header.set_margin_top(8);
    sheet_header.set_margin_bottom(8);

    let sheet_title = gtk4::Label::new(Some("Transfer log"));
    sheet_title.add_css_class("heading");
    sheet_title.set_halign(gtk4::Align::Start);
    sheet_title.set_hexpand(true);

    let sheet_close = gtk4::Button::builder()
        .icon_name("window-close-symbolic")
        .build();
    sheet_close.set_tooltip_text(Some("Close terminal"));

    sheet_header.append(&sheet_title);
    sheet_header.append(&sheet_close);

    sheet_box.append(&sheet_header);
    sheet_box.append(&beam_terminal);

    let beam_bottom_sheet = libadwaita::BottomSheet::new();
    beam_bottom_sheet.set_content(Some(&wizard_bottom_sheet));
    beam_bottom_sheet.set_sheet(Some(&sheet_box));
    beam_bottom_sheet.set_modal(false);
    beam_bottom_sheet.set_can_close(false);

    let sheet_weak_close = beam_bottom_sheet.downgrade();
    sheet_close.connect_clicked(move |_| {
        if let Some(sheet) = sheet_weak_close.upgrade() {
            sheet.set_open(false);
        }
    });

    let stop_transfer = gtk4::Button::with_label("Cancel transfer");
    stop_transfer.add_css_class("destructive-action");
    stop_transfer.set_sensitive(false);
    sheet_header.insert_child_after(&stop_transfer, Some(&sheet_title));
    let running = Rc::new(Cell::new(false));
    let cancelled = Rc::new(Cell::new(false));
    let stop_flag = Rc::clone(&cancelled);
    let terminal = beam_terminal.downgrade();
    stop_transfer.connect_clicked(move |button| {
        if let Some(terminal) = terminal.upgrade() {
            stop_flag.set(true);
            terminal.feed_child(&[3]);
            button.set_sensitive(false);
        }
    });
    let log_sheet = beam_bottom_sheet.downgrade();
    show_beam_log.connect_clicked(move |_| {
        if let Some(sheet) = log_sheet.upgrade() {
            sheet.set_open(true);
        }
    });

    let start_beam_btn_state = start_beam_btn.clone();
    let beam_result = beam_status.clone();
    let beam_running = Rc::clone(&running);
    let stop_button = stop_transfer.clone();
    beam_terminal.connect_child_exited(move |_, status| {
        beam_running.set(false);
        stop_button.set_sensitive(false);
        start_beam_btn_state.set_sensitive(true);
        beam_result.set_text(if cancelled.replace(false) {
            "Transfer canceled"
        } else if glib::spawn_check_exit_status(status).is_ok() {
            "Transfer finished"
        } else {
            "Transfer failed. Open the log for details"
        });
    });

    window.set_content(Some(&beam_bottom_sheet));

    // ----------------------------------------------------
    // THREAD EVENT MESSAGING & ACTIONS
    // ----------------------------------------------------
    let (tx, rx): (Sender<ProgressEvent>, Receiver<ProgressEvent>) = unbounded();
    let (beam_ui_tx, beam_ui_rx): (Sender<BeamUiEvent>, Receiver<BeamUiEvent>) = unbounded();
    let progress_running = Rc::clone(&job_running);
    let progress_restore = Rc::clone(&restore_active);
    let progress_actions = [
        start_backup_btn.clone(),
        start_restore_btn.clone(),
        preview_btn.clone(),
    ];
    let progress_window = window.downgrade();
    let cancel_actions = [cancel_backup.clone(), cancel_restore.clone()];
    let target_progress = restore_progress.clone();
    let target_status = restore_status.clone();
    let source_progress = backup_progress.clone();
    let source_status = backup_status.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        let Some(window) = progress_window.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let (bar, label) = if progress_restore.get() {
            (&target_progress, &target_status)
        } else {
            (&source_progress, &source_status)
        };
        if progress_running.get() {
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
                        BackupPhase::Compressing => "Writing backup",
                        BackupPhase::Encrypting => "Encrypting backup",
                        BackupPhase::Restoring => "Checking archive contents",
                        BackupPhase::ApplyingRestore => "Restoring files and settings",
                        BackupPhase::Done => "Finished",
                    };
                    label.set_text(text);
                }
                ProgressEvent::FileProgress { file_name, .. } => {
                    label.set_text(&format!("Checking {file_name}"))
                }
                ProgressEvent::Preview { summary, paths } => {
                    show_backup_preview(&window, &summary, &paths)
                }
                ProgressEvent::StatusMessage(message) => label.set_text(&message),
                ProgressEvent::Completed | ProgressEvent::Error(_) => {
                    let success = if let ProgressEvent::Error(error) = event {
                        label.set_text(&error);
                        label.add_css_class("error");
                        false
                    } else {
                        true
                    };
                    bar.set_fraction(if success { 1.0 } else { 0.0 });
                    progress_running.set(false);
                    for button in &cancel_actions {
                        button.set_visible(false);
                    }
                    for button in &progress_actions {
                        button.set_sensitive(true);
                        button.set_visible(true);
                    }
                }
                _ => {}
            }
        }
        glib::ControlFlow::Continue
    });

    // Beam UI events: native SAS pairing dialog and the post-receive
    // "restore now?" prompt, both driven from the beam child over the socket.
    let beam_ui_window = window.clone();
    let beam_ui_view_stack = view_stack.clone();
    let beam_ui_sheet = beam_bottom_sheet.clone();
    let beam_ui_archive_row = archive_row.clone();
    let beam_ui_selected = Rc::clone(&selected_archive_path);
    let beam_ui_decrypt_pwd = decrypt_password_entry.clone();
    let beam_ui_recv_pwd = beam_recv_password.clone();
    let beam_ui_window_weak = beam_ui_window.downgrade();
    drop(beam_ui_window);

    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        let Some(beam_ui_window) = beam_ui_window_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        while let Ok(event) = beam_ui_rx.try_recv() {
            match event {
                BeamUiEvent::Pair { sas, host, reply } => {
                    let dialog = libadwaita::AlertDialog::builder()
                        .heading(format!("Pair with {}", host))
                        .body(format!(
                            "Compare this code with the one on {}\n\n{}",
                            host, sas
                        ))
                        .build();
                    dialog.add_response("cancel", "Cancel");
                    dialog.add_response("confirm", "Confirm");
                    dialog.set_response_appearance(
                        "confirm",
                        libadwaita::ResponseAppearance::Suggested,
                    );
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");
                    let reply_cell = Rc::new(RefCell::new(Some(reply)));
                    dialog.connect_response(
                        None,
                        move |dialog: &libadwaita::AlertDialog, response| {
                            let ok = response == "confirm";
                            if let Some(reply) = reply_cell.borrow_mut().take() {
                                let _ = reply.send(ok);
                            }
                            dialog.close();
                        },
                    );
                    dialog.present(Some(&beam_ui_window));
                }
                BeamUiEvent::Received { path } => {
                    let dialog = libadwaita::AlertDialog::builder()
                        .heading("Archive received")
                        .body(format!("Saved to {}", path))
                        .build();
                    dialog.add_response("later", "Later");
                    dialog.add_response("restore", "Open in Restore");
                    dialog.set_response_appearance(
                        "restore",
                        libadwaita::ResponseAppearance::Suggested,
                    );
                    dialog.set_default_response(Some("later"));
                    dialog.set_close_response("later");
                    let archive_cell = Rc::clone(&beam_ui_selected);
                    let archive_row = beam_ui_archive_row.clone();
                    let decrypt_pwd = beam_ui_decrypt_pwd.clone();
                    let recv_pwd = beam_ui_recv_pwd.clone();
                    let view_stack = beam_ui_view_stack.clone();
                    let sheet = beam_ui_sheet.clone();
                    dialog.connect_response(
                        None,
                        move |dialog: &libadwaita::AlertDialog, response| {
                            if response == "restore" {
                                *archive_cell.borrow_mut() = path.clone();
                                update_archive_password(&path, &decrypt_pwd, &archive_row);
                                if decrypt_pwd.is_visible() {
                                    decrypt_pwd.set_text(&recv_pwd.text());
                                }
                                view_stack.set_visible_child_name("restore");
                                sheet.set_open(false);
                            }
                            dialog.close();
                        },
                    );
                    dialog.present(Some(&beam_ui_window));
                }
            }
        }
        glib::ControlFlow::Continue
    });

    let job_actions = [
        start_backup_btn.clone(),
        start_restore_btn.clone(),
        preview_btn.clone(),
    ];
    let backup_buttons = job_actions.clone();
    let backup_job = Rc::clone(&job_running);
    let backup_mode = Rc::clone(&restore_active);
    let tx_backup = tx.clone();
    let backup_cancel = Arc::clone(&cancel_job);
    start_backup_btn.connect_clicked(move |_| {
        let encrypt = encrypt_switch.is_active();
        let password = password_entry.text().to_string();
        let args = BackupArgs {
            archive_path: Some(selected_dest_path.borrow().clone()),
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
        backup_status_panel.set_visible(true);
        backup_status.remove_css_class("error");
        if ![args.apps, args.home, args.flatpak, args.keys, args.networks]
            .into_iter()
            .any(|selected| selected)
        {
            backup_status.set_text("Select at least one item to back up");
            return;
        }
        if args.encrypt_key.as_deref() == Some("") {
            backup_status.set_text("Enter a backup password");
            return;
        }
        backup_cancel.store(false, Ordering::Relaxed);
        cancel_backup.set_sensitive(true);
        cancel_backup.set_visible(true);
        backup_mode.set(false);
        backup_job.set(true);
        backup_status.set_text("Preparing backup");
        for button in &backup_buttons {
            button.set_sensitive(false);
        }
        let tx = tx_backup.clone();
        let cancel = Arc::clone(&backup_cancel);
        thread::spawn(move || {
            let _ = parch_backup::backup::backup::backup_with_cancel(&args, Some(&tx), &cancel);
        });
    });

    for (button, preview) in [(preview_btn, true), (start_restore_btn, false)] {
        let tx = tx.clone();
        let job_running = Rc::clone(&job_running);
        let restore_active = Rc::clone(&restore_active);
        let selected_archive = Rc::clone(&selected_archive_path);
        let restore_target = Rc::clone(&restore_target);
        let replace_files = replace_files.clone();
        let password_entry = decrypt_password_entry.clone();
        let panel = restore_status_panel.clone();
        let status = restore_status.clone();
        let actions = job_actions.clone();
        let cancel = Arc::clone(&cancel_job);
        let cancel_restore = cancel_restore.clone();
        button.connect_clicked(move |_| {
            let path = selected_archive.borrow().clone();
            panel.set_visible(true);
            status.remove_css_class("error");
            if path.is_empty() {
                status.set_text("Choose a backup first");
                return;
            }
            if password_entry.is_visible() && password_entry.text().is_empty() {
                status.set_text("Enter the backup password");
                return;
            }
            let args = RestoreArgs {
                archive_path: path,
                decrypt: password_entry.is_visible(),
                decrypt_key: password_entry
                    .is_visible()
                    .then(|| password_entry.text().to_string()),
                dest: restore_target.borrow().clone(),
                preview,
                overwrite: replace_files.is_active(),
            };
            cancel.store(false, Ordering::Relaxed);
            cancel_restore.set_sensitive(true);
            cancel_restore.set_visible(true);
            job_running.set(true);
            restore_active.set(true);
            status.set_text(if preview {
                "Checking backup"
            } else {
                "Preparing restore"
            });
            for action in &actions {
                action.set_sensitive(false);
            }
            actions[1].set_visible(false);
            actions[2].set_visible(false);
            let tx = tx.clone();
            let cancel = Arc::clone(&cancel);
            thread::spawn(move || {
                if let Err(error) =
                    parch_backup::restore::restore::restore_with_cancel(&args, Some(&tx), &cancel)
                {
                    let _ = tx.send(ProgressEvent::Error(error.to_string()));
                }
            });
        });
    }

    // ----------------------------------------------------
    // BEAM ACTION: run the CLI inside the VTE bottom sheet
    // ----------------------------------------------------
    let start_beam_for_click = start_beam_btn.clone();
    let beam_terminal_for_click = beam_terminal.clone();
    let bottom_sheet_for_click = beam_bottom_sheet.clone();
    let selected_beam_archive_for_click = Rc::clone(&selected_beam_archive);
    let selected_beam_dest_for_click = Rc::clone(&selected_beam_dest);
    let beam_mode_for_click = Rc::clone(&beam_mode_send);
    let beam_live_switch_for_click = beam_live_switch.clone();
    let selected_beam_live_files_for_click = Rc::clone(&selected_beam_live_files);
    let beam_send_password_for_click = beam_send_password.clone();
    let beam_recv_password_for_click = beam_recv_password.clone();
    let beam_port_row_for_click = beam_port_row.clone();
    let beam_peer_row_for_click = beam_peer_row.clone();
    let beam_ctx_ui_tx = beam_ui_tx.clone();
    let status_label_for_beam = beam_status.clone();

    start_beam_btn.connect_clicked(move |_| {
        let is_send = *beam_mode_for_click.borrow();

        let mut argv = vec![std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "parch-backup-gui".to_string())];
        argv.push("--gui-child".to_string());
        argv.push("beam".to_string());

        let mut password: Option<String> = None;

        if is_send {
            let is_live = beam_live_switch_for_click.is_active();
            let archive = selected_beam_archive_for_click.borrow().clone();
            let live_files = selected_beam_live_files_for_click.borrow().clone();

            if !is_live && archive.is_empty() {
                status_label_for_beam.set_text("Choose a backup or select files to send");
                return;
            }

            if is_live && live_files.is_empty() {
                status_label_for_beam.set_text("Choose files or folders to send");
                return;
            }
            let pwd = beam_send_password_for_click.text().to_string();
            if !pwd.is_empty() {
                password = Some(pwd);
            }
            let port = beam_port_row_for_click.text().trim().to_string();
            if !port.is_empty() && port.parse::<u16>().is_err() {
                status_label_for_beam.set_text("Enter a port between 0 and 65535");
                return;
            }
            argv.push("send".to_string());
            if !is_live && !archive.is_empty() {
                argv.push(archive);
            }
            if is_live {
                argv.push("--live".to_string());
                if !live_files.is_empty() {
                    argv.push("--files".to_string());
                    for file in live_files {
                        let path = PathBuf::from(&file);
                        if path.is_absolute() {
                            argv.push(file);
                        } else if let Some(home) = std::env::var_os("HOME") {
                            argv.push(
                                PathBuf::from(home)
                                    .join(path)
                                    .to_string_lossy()
                                    .into_owned(),
                            );
                        }
                    }
                }
            }
            argv.push("--port".to_string());
            argv.push(if port.is_empty() {
                "43331".to_string()
            } else {
                port
            });
            status_label_for_beam.set_text("Starting sender");
        } else {
            let dest = selected_beam_dest_for_click.borrow().clone();
            let pwd = beam_recv_password_for_click.text().to_string();
            if !pwd.is_empty() {
                password = Some(pwd);
            }
            let peer = beam_peer_row_for_click.text().trim().to_string();
            if !peer.is_empty() && peer.parse::<std::net::SocketAddr>().is_err() {
                status_label_for_beam
                    .set_text("Enter an address with a port, such as 192.168.1.20:43331");
                return;
            }
            argv.push("receive".to_string());
            argv.push("--dest".to_string());
            argv.push(if dest.is_empty() {
                "~/Backups".to_string()
            } else {
                dest
            });
            if !peer.is_empty() {
                argv.push("--peer".to_string());
                argv.push(peer);
            }
            status_label_for_beam.set_text("Starting receiver");
        }

        let ctx = BeamTransferCtx {
            bottom_sheet: bottom_sheet_for_click.clone(),
            ui_tx: beam_ctx_ui_tx.clone(),
            password,
            start: start_beam_for_click.clone(),
            status: status_label_for_beam.clone(),
            running: Rc::clone(&running),
            cancel: stop_transfer.clone(),
        };

        if running.get() {
            return;
        }
        match spawn_beam_transfer(&beam_terminal_for_click, &argv, &ctx) {
            Ok(()) => show_beam_log.set_visible(true),
            Err(error) => status_label_for_beam.set_text(&error.to_string()),
        }
    });

    window.present();
}

/// Reveals the bottom sheet and runs `argv` (a `beam` CLI command) inside a
/// PTY owned by the VTE terminal, so pairing prompts, SAS and progress appear
/// directly in the UI. Native dialogs (SAS confirmation, restore prompt) are
/// driven over a Unix socket that the beam child connects to.
fn spawn_beam_transfer(
    terminal: &vte4::Terminal,
    argv: &[String],
    ctx: &BeamTransferCtx,
) -> std::io::Result<()> {
    let pty = vte4::Pty::new_sync(vte4::PtyFlags::DEFAULT, gio::Cancellable::NONE)
        .map_err(std::io::Error::other)?;
    let socket = bind_ui_socket(&ctx.ui_tx, ctx.password.clone())?;
    let sock_path = socket.path().join("ui.sock");
    terminal.set_pty(Some(&pty));
    terminal.reset(true, true);

    let arg_refs: Vec<&str> = argv.iter().map(String::as_str).collect();

    let mut envv: Vec<String> = std::env::vars()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect();
    envv.retain(|entry| {
        !entry.starts_with("PARCHBEAM_UI_SOCKET=") && !entry.starts_with("PARCHBEAM_PASSWORD=")
    });
    envv.push(format!("PARCHBEAM_UI_SOCKET={}", sock_path.display()));
    let env_refs: Vec<&str> = envv.iter().map(String::as_str).collect();

    let sheet_weak = ctx.bottom_sheet.downgrade();
    let terminal_weak = terminal.downgrade();
    let status = ctx.status.clone();
    let start = ctx.start.clone();
    let running = Rc::clone(&ctx.running);
    let cancel = ctx.cancel.clone();
    running.set(true);
    start.set_sensitive(false);
    ctx.bottom_sheet.set_open(true);

    pty.spawn_async(
        None,
        &arg_refs,
        &env_refs,
        glib::SpawnFlags::SEARCH_PATH,
        || {},
        30000,
        gio::Cancellable::NONE,
        move |result| match result {
            Ok(pid) => {
                if let Some(term) = terminal_weak.upgrade() {
                    term.watch_child(pid);
                    cancel.set_sensitive(true);
                    term.grab_focus();
                }
            }
            Err(e) => {
                status.set_text(&format!("Could not start transfer: {e}"));
                running.set(false);
                start.set_sensitive(true);
                let _ = std::fs::remove_file(&sock_path);
                if let Some(sheet) = sheet_weak.upgrade() {
                    sheet.set_open(false);
                }
            }
        },
    );
    Ok(())
}

/// Binds the Unix socket the beam child reports to and spawns the server
/// thread that forwards events to the GUI's main loop. The socket file is
/// removed when the child's connection closes.
fn bind_ui_socket(
    ui_tx: &Sender<BeamUiEvent>,
    password: Option<String>,
) -> std::io::Result<std::sync::Arc<tempfile::TempDir>> {
    use std::os::unix::fs::PermissionsExt;
    let workspace = std::sync::Arc::new(
        tempfile::Builder::new()
            .prefix("parch-beam-ui-")
            .tempdir()?,
    );
    std::fs::set_permissions(workspace.path(), std::fs::Permissions::from_mode(0o700))?;
    let path = workspace.path().join("ui.sock");
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let tx = ui_tx.clone();
    let directory = workspace.clone();
    thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while path.exists() && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    if let Ok(password) = serde_json::to_string(&password) {
                        if writeln!(stream, "{password}").is_ok() {
                            let _ = serve_ui_socket(stream, tx);
                        }
                    }
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(_) => break,
            }
        }
        drop(directory);
    });
    Ok(workspace)
}

/// Reads `sas` and `received` events from the beam child and hands them to
/// the main thread, writing the pairing decision back over the same socket.
fn serve_ui_socket(
    mut stream: std::os::unix::net::UnixStream,
    ui_tx: Sender<BeamUiEvent>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();

    loop {
        line.clear();
        let n = (&mut reader).take(16 * 1024).read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let msg: serde_json::Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        match msg.get("t").and_then(|t| t.as_str()) {
            Some("sas") => {
                let sas = msg
                    .get("sas")
                    .and_then(|s| s.as_str())
                    .unwrap_or_default()
                    .to_string();
                let host = msg
                    .get("host")
                    .and_then(|s| s.as_str())
                    .unwrap_or_default()
                    .to_string();
                let (reply_tx, reply_rx) = unbounded::<bool>();
                if ui_tx
                    .send(BeamUiEvent::Pair {
                        sas,
                        host,
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    break;
                }
                let ok = match reply_rx.recv_timeout(std::time::Duration::from_secs(120)) {
                    Ok(ok) => ok,
                    Err(_) => break,
                };
                let resp = serde_json::json!({ "t": "confirm", "ok": ok });
                if writeln!(stream, "{}", resp).is_err() {
                    break;
                }
            }
            Some("received") => {
                let path = msg
                    .get("path")
                    .and_then(|s| s.as_str())
                    .unwrap_or_default()
                    .to_string();
                if ui_tx.send(BeamUiEvent::Received { path }).is_err() {
                    break;
                }
            }
            _ => {}
        }
    }

    Ok(())
}
