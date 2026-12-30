use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use gtk4::gio;
use gtk4::prelude::*;
use libadwaita::prelude::*;

use parch_backup::events::ProgressEvent;
use parch_backup::transfer::{self, TransferArgs, TransferDirection};

use super::app::{ui_path, JobCoordinator};

#[derive(Clone)]
pub(super) struct TransferHandles {
    pub page: libadwaita::PreferencesPage,
    pub dock: gtk4::Box,
    pub progress: gtk4::ProgressBar,
    pub status: gtk4::Label,
    pub start_btn: gtk4::Button,
    pub cancel_btn: gtk4::Button,
    status_panel: gtk4::Box,
    is_send: Rc<Cell<bool>>,
    selected_archive: Rc<RefCell<String>>,
    selected_dest: Rc<RefCell<String>>,
    send_host_row: libadwaita::EntryRow,
    send_remote_path_row: libadwaita::EntryRow,
    send_port_row: libadwaita::SpinRow,
    recv_host_row: libadwaita::EntryRow,
    recv_remote_path_row: libadwaita::EntryRow,
    recv_port_row: libadwaita::SpinRow,
    job: JobCoordinator,
}

impl TransferHandles {
    pub fn wire_start(&self, all_job_buttons: Vec<gtk4::Button>, cancel_btn: gtk4::Button) {
        let handles = self.clone();
        self.start_btn.connect_clicked(move |_| {
            let direction = if handles.is_send.get() {
                TransferDirection::Send
            } else {
                TransferDirection::Receive
            };

            let args = match direction {
                TransferDirection::Send => {
                    let port = handles.send_port_row.value() as u16;
                    TransferArgs {
                        direction,
                        local_path: handles.selected_archive.borrow().clone(),
                        remote_host: handles.send_host_row.text().to_string(),
                        remote_path: handles.send_remote_path_row.text().to_string(),
                        port: (port != 22).then_some(port),
                    }
                }
                TransferDirection::Receive => {
                    let port = handles.recv_port_row.value() as u16;
                    TransferArgs {
                        direction,
                        local_path: handles.selected_dest.borrow().clone(),
                        remote_host: handles.recv_host_row.text().to_string(),
                        remote_path: handles.recv_remote_path_row.text().to_string(),
                        port: (port != 22).then_some(port),
                    }
                }
            };

            handles.status_panel.set_visible(true);
            handles.status.remove_css_class("error");
            handles.status.remove_css_class("warning");

            if !transfer::is_rsync_available() {
                handles
                    .status
                    .set_text("rsync is not installed. Install it with: sudo pacman -S rsync");
                handles.status.add_css_class("error");
                return;
            }
            if let Err(err) = transfer::validate_args(&args) {
                handles.status.set_text(&err.to_string());
                handles.status.add_css_class("error");
                return;
            }

            handles.job.cancel.store(false, Ordering::Relaxed);
            cancel_btn.set_sensitive(true);
            cancel_btn.set_visible(true);
            handles.job.set_active_job(super::app::ActiveJob::Transfer);
            handles.job.running.set(true);
            handles.job.transfer_has_fraction.set(false);
            handles.progress.set_fraction(0.0);
            handles.status.set_text(if direction == TransferDirection::Send {
                "Connecting to remote host"
            } else {
                "Connecting and fetching backup"
            });
            for btn in &all_job_buttons {
                btn.set_sensitive(false);
            }

            let tx = handles.job.tx.clone();
            let cancel = Arc::clone(&handles.job.cancel);
            thread::spawn(move || {
                if let Err(error) = transfer::transfer_with_cancel(&args, &tx, &cancel) {
                    let _ = tx.send(ProgressEvent::Error(error.to_string()));
                }
            });
        });
    }
}

pub(super) fn build_transfer_page(
    window: &libadwaita::ApplicationWindow,
    job: &JobCoordinator,
) -> TransferHandles {
    let builder = gtk4::Builder::from_resource(&ui_path("transfer_page"));

    let page: libadwaita::PreferencesPage = builder.object("transfer_page").expect("transfer_page");
    let dock: gtk4::Box = builder.object("transfer_dock").expect("transfer_dock");
    let rsync_missing_group: libadwaita::PreferencesGroup = builder
        .object("rsync_missing_group")
        .expect("rsync_missing_group");
    rsync_missing_group.set_visible(!transfer::is_rsync_available());

    let status_panel: gtk4::Box = builder
        .object("transfer_status_panel")
        .expect("transfer_status_panel");
    let progress: gtk4::ProgressBar = builder
        .object("transfer_progress")
        .expect("transfer_progress");
    let status: gtk4::Label = builder.object("transfer_status").expect("transfer_status");
    let start_btn: gtk4::Button = builder
        .object("start_transfer_btn")
        .expect("start_transfer_btn");
    let cancel_btn: gtk4::Button = builder
        .object("cancel_transfer_btn")
        .expect("cancel_transfer_btn");

    let send_toggle: gtk4::ToggleButton = builder.object("send_toggle").expect("send_toggle");
    let send_group: libadwaita::PreferencesGroup = builder.object("send_group").expect("send_group");
    let recv_group: libadwaita::PreferencesGroup = builder.object("recv_group").expect("recv_group");

    let send_archive_row: libadwaita::ActionRow = builder
        .object("send_archive_row")
        .expect("send_archive_row");
    let send_archive_btn: gtk4::Button = builder
        .object("send_archive_btn")
        .expect("send_archive_btn");
    let send_host_row: libadwaita::EntryRow =
        builder.object("send_host_row").expect("send_host_row");
    let send_remote_path_row: libadwaita::EntryRow = builder
        .object("send_remote_path_row")
        .expect("send_remote_path_row");
    let send_port_row: libadwaita::SpinRow =
        builder.object("send_port_row").expect("send_port_row");

    let recv_host_row: libadwaita::EntryRow =
        builder.object("recv_host_row").expect("recv_host_row");
    let recv_remote_path_row: libadwaita::EntryRow = builder
        .object("recv_remote_path_row")
        .expect("recv_remote_path_row");
    let recv_dest_row: libadwaita::ActionRow =
        builder.object("recv_dest_row").expect("recv_dest_row");
    let recv_dest_btn: gtk4::Button = builder.object("recv_dest_btn").expect("recv_dest_btn");
    let recv_port_row: libadwaita::SpinRow =
        builder.object("recv_port_row").expect("recv_port_row");

    let is_send = Rc::new(Cell::new(true));
    let selected_archive = Rc::new(RefCell::new(String::new()));
    let selected_dest = Rc::new(RefCell::new("~/Backups".to_string()));

    // Direction toggle.
    {
        let mode = Rc::clone(&is_send);
        let send_g = send_group.clone();
        let recv_g = recv_group.clone();
        let btn = start_btn.clone();
        send_toggle.connect_toggled(move |toggle| {
            let sending = toggle.is_active();
            mode.set(sending);
            send_g.set_visible(sending);
            recv_g.set_visible(!sending);
            btn.set_label(if sending {
                "Send backup"
            } else {
                "Receive backup"
            });
        });
    }

    // Archive file picker (Send).
    {
        let win_weak = window.downgrade();
        let cell = Rc::clone(&selected_archive);
        let row = send_archive_row.clone();
        send_archive_btn.connect_clicked(move |_| {
            let Some(window) = win_weak.upgrade() else {
                return;
            };
            let dialog = gtk4::FileDialog::builder()
                .title("Select Backup to Send")
                .build();
            let filter = gtk4::FileFilter::new();
            filter.add_pattern("*.pbar");
            filter.set_name(Some("Parch Backup Archives (*.pbar)"));
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));

            let row = row.clone();
            let cell = Rc::clone(&cell);
            dialog.open(Some(&window), gio::Cancellable::NONE, move |result| {
                if let Ok(file) = result {
                    if let Some(path_str) = file.path().and_then(|p| p.to_str().map(str::to_owned))
                    {
                        row.set_subtitle(&path_str);
                        *cell.borrow_mut() = path_str;
                    }
                }
            });
        });
    }

    // Destination folder picker (Receive).
    {
        let win_weak = window.downgrade();
        let cell = Rc::clone(&selected_dest);
        let row = recv_dest_row.clone();
        recv_dest_btn.connect_clicked(move |_| {
            let Some(window) = win_weak.upgrade() else {
                return;
            };
            let dialog = gtk4::FileDialog::builder()
                .title("Select Destination Folder")
                .build();
            let row = row.clone();
            let cell = Rc::clone(&cell);
            dialog.select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
                if let Ok(folder) = result {
                    if let Some(path_str) =
                        folder.path().and_then(|p| p.to_str().map(str::to_owned))
                    {
                        row.set_subtitle(&path_str);
                        *cell.borrow_mut() = path_str;
                    }
                }
            });
        });
    }

    TransferHandles {
        page,
        dock,
        progress,
        status,
        start_btn,
        cancel_btn,
        status_panel,
        is_send,
        selected_archive,
        selected_dest,
        send_host_row,
        send_remote_path_row,
        send_port_row,
        recv_host_row,
        recv_remote_path_row,
        recv_port_row,
        job: job.clone(),
    }
}
