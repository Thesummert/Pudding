#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--file-chooser-portal"))
    {
        return pudding_lib::file_chooser::run();
    }
    pudding_lib::run()
}
