use clap::Parser;
use clash_shell::{
    app::{Application, Options},
    config::Store,
    terminal,
};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let options = Options::parse();
    if let Some(root) = options.managed_daemon.clone() {
        #[cfg(windows)]
        unsafe {
            #[link(name = "kernel32")]
            extern "system" {
                fn FreeConsole() -> i32;
            }
            // A login task may start a console executable; the daemon needs no terminal.
            FreeConsole();
        }
        return clash_shell::managed::run_daemon(root)
            .await
            .map_err(std::io::Error::other);
    }
    let path = match options.config.clone() {
        Some(path) => path,
        None => Store::default_path().map_err(std::io::Error::other)?,
    };
    terminal::run(Application::new(Store::new(path), options)).await
}
