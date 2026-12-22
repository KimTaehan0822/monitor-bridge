#![windows_subsystem = "windows"]

#[allow(dead_code)] // started by the tray app (Task 15)
mod host;
#[allow(dead_code)] // started by the tray app (Task 15)
mod receiver;
#[allow(dead_code)] // started by the tray app (Task 15)
mod uac_link;
#[allow(dead_code)] // started by the tray app (Task 15)
mod clipboard_sync;

#[allow(dead_code)] // opened by the tray app (Task 15)
mod settings_view;
#[allow(dead_code)] // wired to --render-* by Task 15
mod render;

mod ui {
    slint::include_modules!();
}

fn main() {}
