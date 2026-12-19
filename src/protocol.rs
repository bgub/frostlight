pub mod wire;
use anyhow::{Result, bail, ensure};
use std::{
    fmt,
    io::{BufRead, Read},
};

pub const MAX_TRANSFER: usize = 64 * 1024 * 1024;
pub const LIMIT: i32 = 4096;
pub const SHIFT: i32 = 1;
pub const CONTROL: i32 = 2;
pub const OPTION: i32 = 4;
pub const COMMAND: i32 = 8;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size(pub i32, pub i32);
impl Size {
    pub fn valid(self) -> bool {
        let Self(w, h) = self;
        (640..=LIMIT).contains(&w) && (400..=LIMIT).contains(&h) && (w | h) & 1 == 0
    }
    #[cfg(any(target_os = "linux", feature = "mac-client", test))]
    #[cfg_attr(all(target_os = "macos", feature = "mac-client"), allow(dead_code))]
    pub fn fit(self) -> Option<Self> {
        let Self(w, h) = self;
        if w <= 0 || h <= 0 {
            return None;
        }
        let scale = 1f64
            .max(640. / w as f64)
            .max(400. / h as f64)
            .min(LIMIT as f64 / w.max(h) as f64);
        let even = |x: i32| (x as f64 * scale).round() as i32 & !1;
        let size = Self(even(w), even(h));
        size.valid().then_some(size)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Clipboard,
    DragOut,
    Focus,
    Group,
    Close,
    Mute(bool),
    Resize(Size),
    Reset,
    Key(i32, bool, bool, i32),
    Move(i32, i32, i32),
    Button(i32, bool, i32, i32),
    Wheel(i32, i32, i32),
}
use Command::*;
impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Clipboard => write!(f, "C"),
            DragOut => write!(f, "D"),
            Focus => write!(f, "F"),
            Group => write!(f, "G"),
            Close => write!(f, "Q"),
            Mute(b) => write!(f, "U {}", b as u8),
            Resize(Size(w, h)) => write!(f, "S {w} {h}"),
            Reset => write!(f, "R 0 0 0 0"),
            Key(k, d, r, m) => write!(f, "K {k} {} {} {m}", d as u8, r as u8),
            Move(x, y, m) => write!(f, "M {x} {y} 0 {m}"),
            Button(b, d, n, m) => write!(f, "B {b} {} {n} {m}", d as u8),
            Wheel(x, y, m) => write!(f, "W {x} {y} 0 {m}"),
        }
    }
}
impl std::str::FromStr for Command {
    type Err = anyhow::Error;
    fn from_str(line: &str) -> Result<Self> {
        let mut fields = line.split_ascii_whitespace();
        let kind = fields.next();
        let mut number = || -> Result<i32> {
            Ok(fields
                .next()
                .ok_or_else(|| anyhow::anyhow!("missing field"))?
                .parse()?)
        };
        let cmd = match kind {
            Some("C") => Clipboard,
            Some("D") => DragOut,
            Some("F") => Focus,
            Some("G") => Group,
            Some("Q") => Close,
            Some("U") => {
                let v = number()?;
                ensure!(matches!(v, 0 | 1));
                Mute(v == 1)
            }
            Some("S") => {
                let size = Size(number()?, number()?);
                ensure!(size.valid());
                Resize(size)
            }
            _ => {
                let (a, b, c, m) = (number()?, number()?, number()?, number()?);
                ensure!(m & !(SHIFT | CONTROL | OPTION | COMMAND) == 0);
                match kind {
                    Some("R") => Reset,
                    Some("K")
                        if (0..128).contains(&a) && matches!(b, 0 | 1) && matches!(c, 0 | 1) =>
                    {
                        Key(a, b == 1, c == 1, m)
                    }
                    Some("M") if u16::try_from(a).is_ok() && u16::try_from(b).is_ok() => {
                        Move(a, b, m)
                    }
                    Some("B")
                        if (0..3).contains(&a) && matches!(b, 0 | 1) && (0..256).contains(&c) =>
                    {
                        Button(a, b == 1, c, m)
                    }
                    Some("W") => Wheel(a, b, m),
                    _ => bail!("invalid command"),
                }
            }
        };
        ensure!(fields.next().is_none());
        Ok(cmd)
    }
}
pub fn line(r: &mut impl BufRead, buf: &mut String) -> Result<()> {
    buf.clear();
    if r.take(512).read_line(buf)? == 0 {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    ensure!(
        buf.ends_with('\n'),
        "missing or truncated frostlight message"
    );
    buf.pop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes() {
        assert_eq!(Size(1411, 1779).fit(), Some(Size(1410, 1778)));
        assert_eq!(Size(5120, 3200).fit(), Some(Size(4096, 2560)));
        assert_eq!(Size(480, 320).fit(), Some(Size(640, 426)));
        assert_eq!(Size(10, 4096).fit(), None);
    }
    #[test]
    fn commands() {
        for cmd in [
            Clipboard,
            DragOut,
            Focus,
            Group,
            Close,
            Mute(true),
            Resize(Size(640, 400)),
            Reset,
            Key(8, true, false, COMMAND),
            Move(0, 65535, SHIFT),
            Button(2, false, 1, CONTROL),
            Wheel(-2, 5, OPTION),
        ] {
            assert_eq!(cmd.to_string().parse::<Command>().unwrap(), cmd);
        }
        for invalid in [
            "K 128 1 0 0",
            "B -1 0 0 0",
            "M 65536 0 0 0",
            "P -1",
            "P 0",
            "P 67108865",
            "P 3 extra",
            "U 2",
            "A A",
            "S 641 400",
        ] {
            assert!(invalid.parse::<Command>().is_err());
        }
    }
}
