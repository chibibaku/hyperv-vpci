#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod controller;
mod ui;

fn main() {
    let _apartment =
        vpci_core::initialize_com_security().expect("Initialize VirtualPCI COM security");
    gpui::Application::new().run(ui::open_window);
}
