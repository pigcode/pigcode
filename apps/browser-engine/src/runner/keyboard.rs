//! Normalize a DOM key or chord before delivering Chromium keyboard input.

use serde_json::{Value, json};

use super::{BrowserModifier, BrowserRunner};

impl BrowserModifier {
    pub(super) const fn mask(self) -> u8 {
        match self {
            Self::Alt => 1,
            Self::Control => 2,
            Self::Meta => 4,
            Self::Shift => 8,
        }
    }
}

pub(super) fn modifier_mask(modifiers: &[BrowserModifier]) -> u8 {
    modifiers
        .iter()
        .fold(0, |mask, modifier| mask | modifier.mask())
}

pub(super) struct KeyStroke {
    pub(super) key: String,
    code: String,
    virtual_key: u16,
    modifiers: u8,
}

impl KeyStroke {
    pub(super) fn parse(raw: &str, modifiers: &[BrowserModifier]) -> Result<Self, String> {
        // A literal '+' is also a key, as in "Ctrl++".
        let chord = if raw == " " { "Space" } else { raw.trim() };
        let (prefix, main) = if chord == "+" {
            (None, "+")
        } else if let Some(prefix) = chord.strip_suffix("++") {
            (Some(prefix), "+")
        } else {
            chord
                .rsplit_once('+')
                .map_or((None, chord), |(p, k)| (Some(p), k.trim()))
        };
        let mut mask = modifier_mask(modifiers);
        if let Some(prefix) = prefix {
            for part in prefix.split('+') {
                let modifier = match part.trim().to_ascii_lowercase().as_str() {
                    "alt" | "option" => BrowserModifier::Alt,
                    "ctrl" | "control" => BrowserModifier::Control,
                    "cmd" | "command" | "meta" => BrowserModifier::Meta,
                    "shift" => BrowserModifier::Shift,
                    _ => return Err(format!("无效的浏览器组合键修饰键：{part}")),
                };
                mask |= modifier.mask();
            }
        }
        let mut chars = main.chars();
        let first = chars.next().ok_or("组合键缺少主键")?;
        let (key, code, virtual_key) = if chars.next().is_none() && !first.is_control() {
            printable_key(first, mask & BrowserModifier::Shift.mask() != 0)
        } else {
            named_key(main).ok_or_else(|| format!("不支持的浏览器按键：{main}"))?
        };
        Ok(Self {
            key,
            code,
            virtual_key,
            modifiers: mask,
        })
    }

    fn text(&self) -> Option<&str> {
        if self.modifiers & !BrowserModifier::Shift.mask() != 0 {
            return None;
        }
        match self.key.as_str() {
            "Enter" => Some("\r"),
            key if key.chars().count() == 1 => Some(key),
            _ => None,
        }
    }

    fn event(&self, down: bool) -> Value {
        let text = if down { self.text() } else { None };
        let own_modifier = match self.code.as_str() {
            "ShiftLeft" => BrowserModifier::Shift.mask(),
            "ControlLeft" => BrowserModifier::Control.mask(),
            "AltLeft" => BrowserModifier::Alt.mask(),
            "MetaLeft" => BrowserModifier::Meta.mask(),
            _ => 0,
        };
        let modifiers = if down {
            self.modifiers | own_modifier
        } else {
            self.modifiers & !own_modifier
        };
        let kind = match (down, text) {
            (false, _) => "keyUp",
            (true, Some(_)) => "keyDown",
            (true, None) => "rawKeyDown",
        };
        let mut event = json!({
            "type":kind, "key":self.key, "code":self.code,
            "windowsVirtualKeyCode":self.virtual_key, "modifiers":modifiers
        });
        if let Some(text) = text {
            // Chromium generates character/input events for this keyDown.
            event["text"] = json!(text);
        }
        event
    }
}

fn named_key(name: &str) -> Option<(String, String, u16)> {
    let lower = name.to_ascii_lowercase();
    if let Some(number) = lower.strip_prefix('f').and_then(|s| s.parse::<u16>().ok())
        && (1..=24).contains(&number)
    {
        let key = format!("F{number}");
        return Some((key.clone(), key, 111 + number));
    }
    let (key, code, vk) = match lower.as_str() {
        "enter" | "return" => ("Enter", "Enter", 13),
        "space" | "spacebar" => (" ", "Space", 32),
        "tab" => ("Tab", "Tab", 9),
        "esc" | "escape" => ("Escape", "Escape", 27),
        "backspace" => ("Backspace", "Backspace", 8),
        "delete" | "del" => ("Delete", "Delete", 46),
        "insert" | "ins" => ("Insert", "Insert", 45),
        "left" | "arrowleft" => ("ArrowLeft", "ArrowLeft", 37),
        "up" | "arrowup" => ("ArrowUp", "ArrowUp", 38),
        "right" | "arrowright" => ("ArrowRight", "ArrowRight", 39),
        "down" | "arrowdown" => ("ArrowDown", "ArrowDown", 40),
        "home" => ("Home", "Home", 36),
        "end" => ("End", "End", 35),
        "pageup" => ("PageUp", "PageUp", 33),
        "pagedown" => ("PageDown", "PageDown", 34),
        "alt" | "option" => ("Alt", "AltLeft", 18),
        "ctrl" | "control" => ("Control", "ControlLeft", 17),
        "shift" => ("Shift", "ShiftLeft", 16),
        "meta" | "cmd" | "command" => ("Meta", "MetaLeft", 91),
        "capslock" => ("CapsLock", "CapsLock", 20),
        "numlock" => ("NumLock", "NumLock", 144),
        "scrolllock" => ("ScrollLock", "ScrollLock", 145),
        "pause" => ("Pause", "Pause", 19),
        "printscreen" => ("PrintScreen", "PrintScreen", 44),
        "contextmenu" => ("ContextMenu", "ContextMenu", 93),
        _ => return None,
    };
    Some((key.into(), code.into(), vk))
}

fn printable_key(c: char, shift: bool) -> (String, String, u16) {
    if c.is_ascii_alphabetic() {
        let upper = c.to_ascii_uppercase();
        return (
            (if shift { upper } else { c }).to_string(),
            format!("Key{upper}"),
            upper as u16,
        );
    }
    // DOM physical codes use the US reference layout. An unmapped Unicode
    // character still has a logical key and text without claiming a physical key.
    const KEYS: &[(char, char, &str, u16)] = &[
        ('0', ')', "Digit0", 48),
        ('1', '!', "Digit1", 49),
        ('2', '@', "Digit2", 50),
        ('3', '#', "Digit3", 51),
        ('4', '$', "Digit4", 52),
        ('5', '%', "Digit5", 53),
        ('6', '^', "Digit6", 54),
        ('7', '&', "Digit7", 55),
        ('8', '*', "Digit8", 56),
        ('9', '(', "Digit9", 57),
        (';', ':', "Semicolon", 186),
        ('=', '+', "Equal", 187),
        (',', '<', "Comma", 188),
        ('-', '_', "Minus", 189),
        ('.', '>', "Period", 190),
        ('/', '?', "Slash", 191),
        ('\u{60}', '~', "Backquote", 192),
        ('[', '{', "BracketLeft", 219),
        ('\\', '|', "Backslash", 220),
        (']', '}', "BracketRight", 221),
        ('\'', '"', "Quote", 222),
    ];
    if let Some(&(plain, shifted, code, vk)) = KEYS.iter().find(|&&(a, b, _, _)| c == a || c == b) {
        return (
            (if shift && c == plain { shifted } else { c }).to_string(),
            code.into(),
            vk,
        );
    }
    (c.to_string(), String::new(), 0)
}

impl BrowserRunner {
    pub(super) async fn dispatch_key(&self, stroke: &KeyStroke) -> Result<(), String> {
        for down in [true, false] {
            if self
                .cdp
                .input("Input.dispatchKeyEvent", stroke.event(down))
                .await?
                .is_none()
            {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_down_and_up_share_the_dom_key_code_and_modifier_mask() {
        for (raw, extra, key, code, vk, mask) in [
            ("Shift+ArrowLeft", vec![], "ArrowLeft", "ArrowLeft", 37, 8),
            (
                "ArrowLeft",
                vec![BrowserModifier::Shift],
                "ArrowLeft",
                "ArrowLeft",
                37,
                8,
            ),
            (
                "Option+Ctrl+Cmd+Shift+a",
                vec![BrowserModifier::Control],
                "A",
                "KeyA",
                65,
                15,
            ),
            ("Ctrl++", vec![], "+", "Equal", 187, 2),
            ("F12", vec![], "F12", "F12", 123, 0),
        ] {
            let stroke = KeyStroke::parse(raw, &extra).unwrap();
            for down in [true, false] {
                let got = stroke.event(down);
                assert_eq!(
                    got,
                    json!({
                        "type":if down {"rawKeyDown"} else {"keyUp"},"key":key,"code":code,
                        "windowsVirtualKeyCode":vk,"modifiers":mask
                    }),
                    "{raw}"
                );
            }
        }
    }

    #[test]
    fn printable_input_only_carries_text_on_the_down_event() {
        for (raw, text, code) in [
            ("a", "a", "KeyA"),
            ("Shift+a", "A", "KeyA"),
            ("Shift+1", "!", "Digit1"),
            (" ", " ", "Space"),
            ("Return", "\r", "Enter"),
            ("中", "中", ""),
        ] {
            let stroke = KeyStroke::parse(raw, &[]).unwrap();
            assert_eq!(stroke.event(true)["type"], "keyDown");
            assert_eq!(stroke.event(true)["text"], text);
            assert_eq!(stroke.event(true)["code"], code);
            assert!(stroke.event(false).get("text").is_none());
        }
        let shift = KeyStroke::parse("Shift", &[]).unwrap();
        assert_eq!(shift.event(true)["modifiers"], 8);
        assert_eq!(shift.event(false)["modifiers"], 0);
        for bad in [
            "",
            "Ctrl+",
            "Shift++ArrowLeft",
            "Shfit+ArrowLeft",
            "ctrl+not-a-key",
            "F25",
        ] {
            assert!(KeyStroke::parse(bad, &[]).is_err(), "{bad}");
        }
    }
}
