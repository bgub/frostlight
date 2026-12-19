#[cfg(frostlight_client)]
mod clock;
#[cfg(frostlight_client)]
mod connection;
#[cfg(frostlight_host)]
mod host;
#[cfg(frostlight_client)]
mod manager;
mod protocol;
#[cfg(frostlight_client)]
mod settings;
#[cfg(frostlight_client)]
mod viewer;
fn main() -> anyhow::Result<()> {
    #[cfg(frostlight_host)]
    return host::run();
    #[cfg(frostlight_client)]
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
