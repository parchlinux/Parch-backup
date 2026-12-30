//! GTK4 + Libadwaita + Blueprint desktop interface for Parch Backup.

mod app;
mod backup;
mod restore;
mod selection_sheet;
mod transfer;

pub fn run() {
    app::run_app();
}
