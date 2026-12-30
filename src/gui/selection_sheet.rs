use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita::prelude::*;

use super::app::ui_path;

struct PresetItem {
    name: &'static str,
    path: &'static str,
    icon: &'static str,
    subtitle: &'static str,
}

const HOME_PRESETS: &[PresetItem] = &[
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
        subtitle: "GPG keyrings and trust database",
    },
    PresetItem {
        name: "Local Data (.local)",
        path: ".local",
        icon: "folder-remote-symbolic",
        subtitle: "Local application state data",
    },
];

pub(super) fn open_selection_sheet(
    window: &libadwaita::ApplicationWindow,
    target_cell: Rc<RefCell<Vec<String>>>,
    target_row: libadwaita::ActionRow,
    wizard_sheet: &libadwaita::BottomSheet,
    home_only: bool,
) {
    let builder = gtk4::Builder::from_resource(&ui_path("selection_sheet"));
    let sheet_box: gtk4::Box = builder
        .object("selection_sheet_box")
        .expect("selection_sheet_box");
    let home_group: libadwaita::PreferencesGroup =
        builder.object("home_group").expect("home_group");
    let custom_group: libadwaita::PreferencesGroup =
        builder.object("custom_group").expect("custom_group");
    let add_file_btn: gtk4::Button = builder.object("add_file_btn").expect("add_file_btn");
    let add_folder_btn: gtk4::Button = builder.object("add_folder_btn").expect("add_folder_btn");
    let selection_error: gtk4::Label = builder.object("selection_error").expect("selection_error");
    let select_all_btn: gtk4::Button = builder.object("select_all_btn").expect("select_all_btn");
    let clear_all_btn: gtk4::Button = builder.object("clear_all_btn").expect("clear_all_btn");
    let apply_btn: gtk4::Button = builder.object("apply_btn").expect("apply_btn");
    let close_btn: gtk4::Button = builder.object("close_btn").expect("close_btn");

    let current_selected = target_cell.borrow().clone();
    let check_rows: Rc<RefCell<Vec<(String, gtk4::CheckButton)>>> =
        Rc::new(RefCell::new(Vec::new()));

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut preset_count = 0;
    for item in HOME_PRESETS {
        if !home.as_ref().is_some_and(|h| h.join(item.path).exists()) {
            continue;
        }
        preset_count += 1;
        let is_active = current_selected.iter().any(|path| path == item.path);

        let row = libadwaita::ActionRow::builder()
            .title(item.name)
            .subtitle(item.subtitle)
            .build();
        let icon = gtk4::Image::from_icon_name(item.icon);
        row.add_prefix(&icon);

        let check = gtk4::CheckButton::builder()
            .active(is_active)
            .valign(gtk4::Align::Center)
            .build();
        row.add_suffix(&check);
        row.set_activatable_widget(Some(&check));
        home_group.add(&row);
        check_rows.borrow_mut().push((item.path.to_string(), check));
    }
    if preset_count == 0 {
        home_group.set_visible(false);
    }

    for (button, is_folder) in [(add_file_btn, false), (add_folder_btn, true)] {
        let win_weak = window.downgrade();
        let group = custom_group.clone();
        let rows = Rc::clone(&check_rows);
        let error = selection_error.clone();
        let home = home.clone();
        button.connect_clicked(move |_| {
            let Some(window) = win_weak.upgrade() else {
                return;
            };
            let dialog = gtk4::FileDialog::builder()
                .title(if is_folder {
                    "Choose a folder"
                } else {
                    "Choose a file"
                })
                .build();
            let rows = Rc::clone(&rows);
            let group = group.clone();
            let home = home.clone();
            let error = error.clone();
            let on_done = move |result: Result<gio::File, glib::Error>| {
                let Ok(file) = result else { return };
                let Some(path) = file.path() else {
                    set_error(&error, "Choose a local file or folder");
                    return;
                };
                let relative = home.as_deref().and_then(|h| path.strip_prefix(h).ok());
                if home_only && relative.is_none_or(|p| p.as_os_str().is_empty()) {
                    set_error(&error, "Choose a file or folder inside your home folder");
                    return;
                }
                let Some(path_str) = relative
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(&path)
                    .to_str()
                    .map(str::to_owned)
                else {
                    set_error(&error, "This filename cannot be used");
                    return;
                };
                set_error(&error, "");
                if let Some((_, check)) = rows.borrow().iter().find(|(v, _)| v == &path_str) {
                    check.set_active(true);
                    return;
                }
                add_selection_row(&group, &rows, path_str);
            };
            if is_folder {
                dialog.select_folder(Some(&window), gio::Cancellable::NONE, on_done);
            } else {
                dialog.open(Some(&window), gio::Cancellable::NONE, on_done);
            }
        });
    }

    for path in current_selected {
        if !check_rows.borrow().iter().any(|(v, _)| v == &path) {
            add_selection_row(&custom_group, &check_rows, path);
        }
    }

    let rows_all = Rc::clone(&check_rows);
    select_all_btn.connect_clicked(move |_| {
        for (_, check) in rows_all.borrow().iter() {
            check.set_active(true);
        }
    });

    let rows_clear = Rc::clone(&check_rows);
    clear_all_btn.connect_clicked(move |_| {
        for (_, check) in rows_clear.borrow().iter() {
            check.set_active(false);
        }
    });

    let sheet_weak = wizard_sheet.downgrade();
    close_btn.connect_clicked(move |_| {
        if let Some(sheet) = sheet_weak.upgrade() {
            sheet.set_open(false);
        }
    });

    let sheet_weak = wizard_sheet.downgrade();
    apply_btn.connect_clicked(move |_| {
        let selected: Vec<String> = check_rows
            .borrow()
            .iter()
            .filter(|(_, check)| check.is_active())
            .map(|(path, _)| path.clone())
            .collect();

        if selected.is_empty() && !home_only {
            set_error(&selection_error, "Select at least one file or folder");
            return;
        }
        *target_cell.borrow_mut() = selected.clone();
        let subtitle = if selected.is_empty() {
            "All home files".to_string()
        } else {
            format!("{} selected", selected.len())
        };
        target_row.set_subtitle(&subtitle);

        if let Some(sheet) = sheet_weak.upgrade() {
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

fn set_error(label: &gtk4::Label, message: &str) {
    label.set_text(message);
    label.set_visible(!message.is_empty());
}
