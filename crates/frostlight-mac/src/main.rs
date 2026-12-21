mod host;

use frostlight_proto::{protocol, quic};

fn main() -> anyhow::Result<()> {
    host::run()
}
