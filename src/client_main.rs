mod clock;
mod connection;
mod manager;
mod protocol;
mod quic;
mod settings;
mod viewer;

fn main() -> anyhow::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some("--build-profile".as_ref()) {
        println!("{}", if cfg!(apple_session) { "full" } else { "core" });
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some("manager".as_ref()) {
        return manager::run();
    }
    viewer::run()
}
