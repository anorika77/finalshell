pub mod app_runtime;
pub mod application_sessions;
pub mod cloudsync_providers;
pub mod cloudsync_settings;
pub mod key_manager;
pub mod remotefs;
pub mod keystore;
pub mod geo;
pub mod fileicons;
pub mod cloudsync;
pub mod archive;
pub mod config;
pub mod command_tools;
pub mod forward;
pub mod importer;
pub mod monitor;
pub mod processes;
pub mod session;
pub mod settings;
pub mod sftp;
pub mod ssh;
pub mod table_import;
pub mod terminal;
pub mod terminal_input;
pub mod terminal_manager;
pub mod terminal_screen;

fn main() {
    println!("FinalShell Rust rewrite");
}

#[cfg(test)]
mod tests {
    #[test]
    fn basic_arithmetic() {
        assert_eq!(2 + 2, 4);
    }
}
