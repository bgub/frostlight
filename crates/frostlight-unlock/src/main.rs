mod auth;
mod channel;
mod lifecycle;
mod password;
mod probe;
mod reconnect;
mod service;
mod tunnel;

use anyhow::{Result, bail};
use frostlight_session::settings::{Machines, machine_args};
use std::env;

const USAGE: &str = "usage: frostlight unlock [--machine HOST_OR_ID] <ensure|status|stop|serve|click X Y [left|right|middle]>";

fn main() -> Result<()> {
    let raw: Vec<String> = env::args().skip(1).collect();
    if raw == ["--reconnect-capability"] {
        println!("{}", reconnect::CAPABILITY);
        return Ok(());
    }
    if raw == ["--lock-events-capability"] {
        println!("{}", lifecycle::CAPABILITY);
        return Ok(());
    }
    if matches!(raw.first().map(String::as_str), Some("-h" | "--help")) {
        println!("{USAGE}");
        return Ok(());
    }
    let (selector, rest) = machine_args(raw.into_iter())?;
    let machines = Machines::load()?;
    let machine = machines.resolve(selector.as_deref())?;

    match rest.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["ensure"] => service::ensure_unlocked(machine),
        ["status"] => service::status(machine),
        ["stop"] => service::stop(machine),
        ["serve"] => service::serve(machine),
        ["click", x, y] => service::click(machine, x.parse()?, y.parse()?, 1),
        ["click", x, y, btn] => {
            let mask = match *btn {
                "left" | "1" => 1,
                "middle" | "2" => 2,
                "right" | "3" => 4,
                _ => bail!("expected button left, middle, or right"),
            };
            service::click(machine, x.parse()?, y.parse()?, mask)
        }
        _ => bail!("{USAGE}"),
    }
}
