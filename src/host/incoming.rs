use super::{
    Command, acknowledgeFrame, frostlightPrivacyHeartbeat,
    output::{GEOMETRY, Output},
};
use crate::protocol::{
    MAX_TRANSFER,
    wire::{Assembly, CHUNK, CLIP, Header},
};
use anyhow::{Context, Result, bail, ensure};
use std::{io::Read, sync::atomic::Ordering};

#[derive(Default)]
pub(super) struct Incoming {
    ping: u64,
    paste: Assembly,
    transfer: u64,
}
pub(super) enum Action {
    Command(Command),
    Paste(Vec<u8>),
    Continue,
}
fn number(s: &str) -> Result<u64> {
    Ok(s.parse()?)
}
impl Incoming {
    pub fn parse(
        &mut self,
        out: &Output,
        text: &str,
        r: &mut impl Read,
        clipboard: bool,
    ) -> Result<Action> {
        if let Some(input) = text.strip_prefix("I ") {
            let (g, cmd) = input.split_once(' ').context("Invalid input")?;
            let cmd = cmd.parse()?;
            return Ok(
                if current_input(cmd, number(g)?, GEOMETRY.load(Ordering::SeqCst)) {
                    Action::Command(cmd)
                } else {
                    Action::Continue
                },
            );
        }
        // Keep frame ACKs and heartbeat traffic on the stack.
        let mut parts = [""; 5];
        let mut count = 0;
        for field in text.split_ascii_whitespace() {
            ensure!(count < parts.len(), "Too many command fields");
            parts[count] = field;
            count += 1;
        }
        match &parts[..count] {
            ["PING", id] => {
                let id = number(id)?;
                ensure!(id == self.ping.checked_add(1).unwrap_or(0) && id != 0);
                self.ping = id;
                if out.private {
                    unsafe { frostlightPrivacyHeartbeat() };
                }
                out.pong(id);
            }
            ["A", id, us] => {
                let f = out
                    .ack(number(id)?, number(us)?)
                    .context("Unexpected frame ACK")?;
                unsafe { acknowledgeFrame(f.ack_us, f.decode_us, f.queued_us, f.bytes) };
            }
            ["X", id, total, offset, len] if clipboard => {
                let id = number(id)?;
                let total = total.parse::<usize>()?;
                let offset = offset.parse::<usize>()?;
                let len = len.parse::<usize>()?;
                ensure!(
                    total <= MAX_TRANSFER && offset < total && len == (total - offset).min(CHUNK)
                );
                if offset == 0 {
                    ensure!(id > self.transfer);
                    self.transfer = id;
                }
                self.paste.push(
                    Header {
                        kind: CLIP,
                        id,
                        total,
                        offset,
                        len,
                        ..Default::default()
                    },
                    r,
                )?;
            }
            ["CANCEL", id] if clipboard => self.paste.cancel(number(id)?)?,
            ["COMMIT", id, g] if clipboard => {
                let bytes = self.paste.finish(number(id)?)?;
                if number(g)? != GEOMETRY.load(Ordering::SeqCst) {
                    out.record(crate::protocol::wire::NAK, &[]);
                } else {
                    return Ok(Action::Paste(bytes));
                }
            }
            _ => bail!("Invalid stream command"),
        }
        Ok(Action::Continue)
    }
}
fn current_input(cmd: Command, g: u64, actual: u64) -> bool {
    use Command::*;
    g == actual
        || matches!(
            cmd,
            Reset
                | Focus
                | Group
                | Close
                | Key(_, false, ..)
                | Button(_, false, ..)
                | Mute(_)
                | Clipboard
                | Resize(_)
        )
}
#[test]
fn stale_press_and_release() {
    assert!(!current_input(Command::Button(0, true, 1, 0), 3, 4));
    assert!(current_input(Command::Button(0, false, 1, 0), 3, 4));
    assert!(current_input(Command::Reset, 3, 4));
    assert!(current_input(Command::Focus, 3, 4));
    assert!(current_input(Command::Group, 3, 4));
    assert!(current_input(Command::Close, 3, 4));
    assert!(!current_input(Command::Move(1, 1, 0), 0, 1));
}

#[test]
fn paste_commit_and_cancel() -> Result<()> {
    let out = Output::new(false, false);
    let mut input = Incoming::default();
    let parse = |input: &mut Incoming, line: &str| input.parse(&out, line, &mut &b"abc"[..], true);
    assert!(parse(&mut input, "COMMIT 1 1").is_err());
    parse(&mut input, "X 1 3 0 3")?;
    parse(&mut input, "CANCEL 1")?;
    assert!(parse(&mut input, "COMMIT 1 1").is_err());
    assert!(parse(&mut input, "X 1 3 0 3").is_err());
    parse(&mut input, "X 2 3 0 3")?;
    assert!(matches!(parse(&mut input, "COMMIT 2 0")?, Action::Continue));
    parse(&mut input, "X 3 3 0 3")?;
    assert!(matches!(parse(&mut input,"COMMIT 3 1")?,Action::Paste(b) if b==b"abc"));
    assert!(parse(&mut input, "X 4 67108865 0 16384").is_err());
    assert!(parse(&mut input, "PING 2").is_err());
    parse(&mut input, "PING 1")?;
    assert!(parse(&mut input, "PING 1").is_err());
    assert!(parse(&mut input, "I 1 A").is_err());
    assert!(parse(&mut input, "X 4 3 0 3 extra").is_err());
    assert!(parse(&mut input, "P 3").is_err());
    Ok(())
}
