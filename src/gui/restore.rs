use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use chrono::{DateTime, Local};
use gtk4::gio;
use gtk4::prelude::*;
use libadwaita::prelude::*;

use parch_backup::cli::RestoreArgs;
use parch_backup::events::ProgressEvent;
use parch_backup::restore;
use parch_backup::utils::{self, human_size};

use super::app::{ui_path, JobCoordinator};

#[derive(Clone)]
pub(super) struct RestoreHandles {
    pub page: libadwaita::PreferencesPage,
    pub dock: gtk4::Box,
    pub progress: gtk4::ProgressBar,
    pub status: gtk4::Label,
    pub preview_btn: gtk4::Button,
    pub start_btn: gtk4::Button,
    pub cancel_btn: gtk4::Button,
    pub archive_btn: gtk4::Button,
    pub refresh_btn: gtk4::Button,
    status_panel: gtk4::Box,
    archive_row: libadwaita::ActionRow,
    archive_info_row: libadwaita::ActionRow,
    decrypt_password_entry: libadwaita::PasswordEntryRow,
    recent_group: libadwaita::PreferencesGroup,
    recent_rows: Rc<RefCell<Vec<gtk4::Widget>>>,
    selected_archive: Rc<RefCell<String>>,
    restore_target: Rc<RefCell<Option<String>>>,
    replace_files: libadwaita::SwitchRow,
    view_stack: libadwaita::ViewStack,
    job: JobCoordinator,
}

impl RestoreHandles {
    pub fn refresh_recent(&self) {
        for widget in self.recent_rows.borrow_mut().drain(..) {
            self.recent_group.remove(&widget);
        }

        let dir = utils::expand_user_path("~/Backups");
        let entries = match list_recent_archives(&dir) {
            Ok(list) => list,
            Err(error) => {
                let row = libadwaita::ActionRow::builder()
                    .title("Could not read ~/Backups")
                    .subtitle(&error.to_string())
                    .use_markup(false)
                    .build();
                let icon = gtk4::Image::from_icon_name("dialog-warning-symbolic");
                icon.add_css_class("warning");
                row.add_prefix(&icon);
                self.recent_group.add(&row);
                self.recent_rows.borrow_mut().push(row.upcast());
                return;
            }
        };

        if entries.is_empty() {
            let row = libadwaita::ActionRow::builder()
                .title("No backups found yet")
                .subtitle("Create your first backup to see it here")
                .build();
            let create_btn = gtk4::Button::builder()
                .label("Create backup")
                .valign(gtk4::Align::Center)
                .build();
            let stack = self.view_stack.clone();
            create_btn.connect_clicked(move |_| {
                stack.set_visible_child_name("backup");
            });
            row.add_suffix(&create_btn);
            self.recent_group.add(&row);
            self.recent_rows.borrow_mut().push(row.upcast());
            return;
        }

        for entry in entries.into_iter().take(12) {
            let mut details = vec![human_size(entry.size_bytes)];
            if let Some(when) = entry.modified_label {
                details.push(when);
            }
            details.push(if entry.encrypted {
                "Encrypted".to_string()
            } else {
                "Unencrypted".to_string()
            });

            let row = libadwaita::ActionRow::builder()
                .title(&entry.file_name)
                .subtitle(&details.join(" · "))
                .use_markup(false)
                .activatable(true)
                .build();
            let icon_name = if entry.encrypted {
                "changes-prevent-symbolic"
            } else {
                "package-x-generic-symbolic"
            };
            row.add_prefix(&gtk4::Image::from_icon_name(icon_name));
            row.add_suffix(&gtk4::Image::from_icon_name("go-next-symbolic"));

            let path_str = entry.path.to_string_lossy().into_owned();
            let handles = self.clone();
            row.connect_activated(move |_| {
                *handles.selected_archive.borrow_mut() = path_str.clone();
                update_archive_selection(
                    &path_str,
                    &handles.decrypt_password_entry,
                    &handles.archive_row,
                    &handles.archive_info_row,
                );
                handles.job.show_toast("Backup selected");
            });

            self.recent_group.add(&row);
            self.recent_rows.borrow_mut().push(row.upcast());
        }
    }

    pub fn wire_actions(&self, all_job_buttons: Vec<gtk4::Button>, cancel_btn: gtk4::Button) {
        for (button, preview) in [(&self.preview_btn, true), (&self.start_btn, false)] {
            let job = self.job.clone();
            let selected_archive = Rc::clone(&self.selected_archive);
            let restore_target = Rc::clone(&self.restore_target);
            let replace_files = self.replace_files.clone();
            let password_entry = self.decrypt_password_entry.clone();
            let panel = self.status_panel.clone();
            let status = self.status.clone();
            let progress = self.progress.clone();
            let actions = all_job_buttons.clone();
            let cancel_btn = cancel_btn.clone();

            button.connect_clicked(move |_| {
                let path = selected_archive.borrow().clone();
                panel.set_visible(true);
                status.remove_css_class("error");
                status.remove_css_class("warning");
                if path.is_empty() {
                    status.set_text("Choose a backup file first");
                    status.add_css_class("error");
                    return;
                }
                if password_entry.is_visible() && password_entry.text().is_empty() {
                    status.set_text("Enter the backup password");
                    status.add_css_class("error");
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

                job.cancel.store(false, Ordering::Relaxed);
                cancel_btn.set_sensitive(true);
                cancel_btn.set_visible(true);
                job.running.set(true);
                job.set_active_job(super::app::ActiveJob::Restore);
                progress.set_fraction(0.0);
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

                let tx = job.tx.clone();
                let cancel = Arc::clone(&job.cancel);
                thread::spawn(move || {
                    if let Err(error) = restore::restore_with_cancel(&args, Some(&tx), &cancel) {
                        let _ = tx.send(ProgressEvent::Error(error.to_string()));
                    }
                });
            });
        }
    }
}

struct RecentArchive {
    path: PathBuf,
    file_name: String,
    size_bytes: u64,
    modified_label: Option<String>,
    encrypted: bool,
}

fn list_recent_archives(dir: &Path) -> std::io::Result<Vec<RecentArchive>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pbar") || !path.is_file() {
            continue;
        }
        let Ok(header) = restore::inspect_header(&path) else {
            continue;
        };
        let meta = entry.metadata()?;
        let modified = meta.modified().ok();
        let modified_label = modified.map(|time| {
            let dt: DateTime<Local> = time.into();
            dt.format("%Y-%m-%d %H:%M").to_string()
        });
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        items.push((
            modified,
            RecentArchive {
                path,
                file_name,
                size_bytes: meta.len(),
                modified_label,
                encrypted: header.is_encrypted(),
            },
        ));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(items.into_iter().map(|(_, item)| item).collect())
}

fn update_archive_selection(
    path: &str,
    password: &libadwaita::PasswordEntryRow,
    row: &libadwaita::ActionRow,
    info_row: &libadwaita::ActionRow,
) {
    password.set_text("");
    let file_path = Path::new(path);
    match restore::inspect_header(file_path) {
        Ok(header) => {
            password.set_visible(header.is_encrypted());
            row.set_subtitle(path);

            let mut parts = Vec::new();
            if let Ok(meta) = fs::metadata(file_path) {
                parts.push(human_size(meta.len()));
            }
            parts.push(if header.is_encrypted() {
                "Encrypted (AES-256-GCM)".to_string()
            } else {
                "Unencrypted".to_string()
            });
            if header.is_compressed() {
                parts.push("Compressed".to_string());
            }
            info_row.set_subtitle(&parts.join(" · "));
            info_row.set_visible(true);
        }
        Err(error) => {
            password.set_visible(false);
            info_row.set_visible(false);
            row.set_subtitle(&format!("Cannot open this backup: {error}"));
        }
    }
}

pub(super) fn show_backup_preview(
    window: &libadwaita::ApplicationWindow,
    summary: &str,
    paths: &[String],
) {
    let builder = gtk4::Builder::from_resource(&ui_path("preview_dialog"));
    let dialog: libadwaita::Dialog = builder.object("preview_dialog").expect("preview_dialog");
    let preview_summary: gtk4::Label = builder.object("preview_summary").expect("preview_summary");
    let preview_note: gtk4::Label = builder.object("preview_note").expect("preview_note");
    let preview_text: gtk4::TextView = builder.object("preview_text").expect("preview_text");

    preview_summary.set_text(summary);
    if paths.len() == 1000 {
        preview_note.set_text("Showing the first 1,000 file entries");
        preview_note.set_visible(true);
    }
    let body = if paths.is_empty() {
        "(No home or key files in this archive)".to_string()
    } else {
        paths.join("\n")
    };
    preview_text.buffer().set_text(&body);

    dialog.present(Some(window));
}

pub(super) fn build_restore_page(
    window: &libadwaita::ApplicationWindow,
    view_stack: &libadwaita::ViewStack,
    job: &JobCoordinator,
    initial_archive_path: Option<String>,
) -> RestoreHandles {
    let builder = gtk4::Builder::from_resource(&ui_path("restore_page"));

    let page: libadwaita::PreferencesPage = builder.object("restore_page").expect("restore_page");
    let dock: gtk4::Box = builder.object("restore_dock").expect("restore_dock");
    let status_panel: gtk4::Box = builder
        .object("restore_status_panel")
        .expect("restore_status_panel");
    let progress: gtk4::ProgressBar = builder
        .object("restore_progress")
        .expect("restore_progress");
    let status: gtk4::Label = builder.object("restore_status").expect("restore_status");
    let preview_btn: gtk4::Button = builder.object("preview_btn").expect("preview_btn");
    let start_btn: gtk4::Button = builder
        .object("start_restore_btn")
        .expect("start_restore_btn");
    let cancel_btn: gtk4::Button = builder
        .object("cancel_restore_btn")
        .expect("cancel_restore_btn");

    let archive_row: libadwaita::ActionRow = builder.object("archive_row").expect("archive_row");
    let archive_info_row: libadwaita::ActionRow =
        builder.object("archive_info_row").expect("archive_info_row");
    let archive_btn: gtk4::Button = builder.object("archive_button").expect("archive_button");
    let decrypt_password_entry: libadwaita::PasswordEntryRow = builder
        .object("decrypt_password_entry")
        .expect("decrypt_password_entry");

    let recent_group: libadwaita::PreferencesGroup =
        builder.object("recent_group").expect("recent_group");
    let refresh_btn: gtk4::Button = builder
        .object("refresh_recent_btn")
        .expect("refresh_recent_btn");

    let restore_target_row: libadwaita::ActionRow = builder
        .object("restore_target_row")
        .expect("restore_target_row");
    let restore_folder_btn: gtk4::Button = builder
        .object("restore_folder_btn")
        .expect("restore_folder_btn");
    let restore_home_btn: gtk4::Button =
        builder.object("restore_home_btn").expect("restore_home_btn");
    let replace_files: libadwaita::SwitchRow =
        builder.object("replace_files").expect("replace_files");

    let selected_archive = Rc::new(RefCell::new(
        initial_archive_path.clone().unwrap_or_default(),
    ));
    let restore_target = Rc::new(RefCell::new(None::<String>));

    if let Some(path) = &initial_archive_path {
        update_archive_selection(path, &decrypt_password_entry, &archive_row, &archive_info_row);
    }

    // Archive file picker.
    let win_weak = window.downgrade();
    let archive_cell = Rc::clone(&selected_archive);
    let row_clone = archive_row.clone();
    let info_clone = archive_info_row.clone();
    let pwd_clone = decrypt_password_entry.clone();
    archive_btn.connect_clicked(move |_| {
        let Some(window) = win_weak.upgrade() else {
            return;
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

        let row = row_clone.clone();
        let info = info_clone.clone();
        let pwd = pwd_clone.clone();
        let cell = Rc::clone(&archive_cell);
        dialog.open(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path_str) = file.path().and_then(|p| p.to_str().map(str::to_owned)) {
                    update_archive_selection(&path_str, &pwd, &row, &info);
                    *cell.borrow_mut() = path_str;
                }
            }
        });
    });

    // Restore destination picker.
    let win_weak = window.downgrade();
    let target_cell = Rc::clone(&restore_target);
    let target_row_clone = restore_target_row.clone();
    let home_btn_clone = restore_home_btn.clone();
    restore_folder_btn.connect_clicked(move |_| {
        let Some(window) = win_weak.upgrade() else {
            return;
        };
        let target = Rc::clone(&target_cell);
        let row = target_row_clone.clone();
        let home = home_btn_clone.clone();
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
    let home_row = restore_target_row.clone();
    restore_home_btn.connect_clicked(move |button| {
        *home_target.borrow_mut() = None;
        home_row.set_title("My home folder");
        home_row.set_subtitle("Includes apps, keys, and Wi-Fi profiles");
        button.set_visible(false);
    });

    let handles = RestoreHandles {
        page,
        dock,
        progress,
        status,
        preview_btn,
        start_btn,
        cancel_btn,
        archive_btn,
        refresh_btn: refresh_btn.clone(),
        status_panel,
        archive_row,
        archive_info_row,
        decrypt_password_entry,
        recent_group,
        recent_rows: Rc::new(RefCell::new(Vec::new())),
        selected_archive,
        restore_target,
        replace_files,
        view_stack: view_stack.clone(),
        job: job.clone(),
    };

    handles.refresh_recent();

    let handles_for_refresh = handles.clone();
    refresh_btn.connect_clicked(move |_| {
        handles_for_refresh.refresh_recent();
    });

    handles
}
