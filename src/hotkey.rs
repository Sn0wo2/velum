use std::fmt;

const VK_F1: u16 = 0x70;
const VK_F4: u16 = 0x73;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Modifiers {
    pub(crate) ctrl: bool,
    pub(crate) alt: bool,
    pub(crate) shift: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Hotkey {
    pub(crate) modifiers: Modifiers,
    pub(crate) vk: u16,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self {
            modifiers: Modifiers {
                ctrl: true,
                alt: true,
                shift: true,
            },
            vk: VK_F1 + 10,
        }
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.modifiers.alt {
            f.write_str("Alt+")?;
        }
        if self.modifiers.shift {
            f.write_str("Shift+")?;
        }
        if self.vk >= VK_F1 {
            write!(f, "F{}", self.vk - VK_F1 + 1)
        } else {
            write!(f, "{}", char::from(self.vk as u8))
        }
    }
}

impl Hotkey {
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        let invalid = || {
            "use at least two distinct modifiers from Ctrl, Alt, Shift, then F1-F11; \
             A-Z and 0-9 require all three modifiers; Alt+F4 combinations are reserved"
                .to_owned()
        };
        let mut parts = value.split('+');
        let key = parts.next_back().unwrap_or_default();
        let mut modifiers = Modifiers {
            ctrl: false,
            alt: false,
            shift: false,
        };
        let mut count = 0;
        for part in parts {
            let flag = if part.eq_ignore_ascii_case("ctrl") {
                &mut modifiers.ctrl
            } else if part.eq_ignore_ascii_case("alt") {
                &mut modifiers.alt
            } else if part.eq_ignore_ascii_case("shift") {
                &mut modifiers.shift
            } else {
                return Err(invalid());
            };
            if *flag {
                return Err(invalid());
            }
            *flag = true;
            count += 1;
        }
        if count < 2 {
            return Err(invalid());
        }
        let vk = match key.as_bytes() {
            [c] if count == 3 && c.is_ascii_alphanumeric() => u16::from(c.to_ascii_uppercase()),
            [b'f' | b'F', n @ b'1'..=b'9'] => VK_F1 + u16::from(n - b'1'),
            [b'f' | b'F', b'1', n @ b'0'..=b'1'] => VK_F1 + 9 + u16::from(n - b'0'),
            _ => return Err(invalid()),
        };
        if vk == VK_F4 && modifiers.alt {
            return Err(invalid());
        }
        Ok(Self { modifiers, vk })
    }
}
