#[cfg(target_os = "linux")]
mod clock;
#[cfg(target_os = "linux")]
mod connection;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "linux")]
mod manager;
mod protocol;
mod quic;
#[cfg(target_os = "linux")]
mod settings;
#[cfg(target_os = "linux")]
mod viewer;
fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    return host::run();
    #[cfg(target_os = "linux")]
    {
        if std::env::args_os().nth(1).as_deref() == Some("--build-profile".as_ref()) {
            println!("{}", if cfg!(apple_session) { "full" } else { "core" });
            return Ok(());
        }
        if std::env::args_os().nth(1).as_deref() == Some("manager".as_ref()) {
            return manager::run();
        }
        viewer::run()
    }
}
