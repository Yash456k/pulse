// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // A dock needs screen coordinates and global shortcuts. Select XWayland
    // before GTK starts, respecting an explicit GDK_BACKEND override.
    #[cfg(target_os = "linux")]
    if std::env::var_os("GDK_BACKEND").is_none()
        && std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
    {
        std::env::set_var("GDK_BACKEND", "x11");
    }
    pulse_lib::run()
}
