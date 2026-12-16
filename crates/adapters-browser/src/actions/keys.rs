use serde_json::{json, Value};

use agistack_core::ports::CoreResult;

use crate::host::tool_err;

/// `browser_type` insertion mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TypeMode {
    /// `Input.insertText` (default; fast, full Unicode).
    Insert,
    /// Per-key `Input.dispatchKeyEvent` rawKeyDown/keyUp pairs.
    Keys,
}

/// Shifted digit-row symbols in digit order (Shift+0 … Shift+9, US layout).
const SHIFTED_DIGIT_SYMBOLS: &str = ")!@#$%^&*(";

/// One row of the `keys`-mode key-descriptor table. Letters, digits, and
/// shifted digit symbols are derived arithmetically in
/// [`KeyCoords::for_char`]; this table covers the remaining punctuation
/// (chars shifted and unshifted on the same physical key share a row), the
/// control keys reachable from text, and the named navigation keys — arrows,
/// Home/End, PageUp/PageDown have no char representation yet, but pinning
/// their coordinates here keeps the table the single source of truth.
struct KeyRow {
    /// Chars that produce this key (empty when no char reaches it).
    chars: &'static str,
    /// `key` value reported for non-printable chars; printable chars report
    /// themselves as `key`/`text`.
    key: &'static str,
    code: &'static str,
    vk: u32,
}

const KEY_TABLE: &[KeyRow] = &[
    KeyRow {
        chars: " ",
        key: " ",
        code: "Space",
        vk: 32,
    },
    KeyRow {
        chars: "-_",
        key: "-",
        code: "Minus",
        vk: 189,
    },
    KeyRow {
        chars: "=+",
        key: "=",
        code: "Equal",
        vk: 187,
    },
    KeyRow {
        chars: "[{",
        key: "[",
        code: "BracketLeft",
        vk: 219,
    },
    KeyRow {
        chars: "]}",
        key: "]",
        code: "BracketRight",
        vk: 221,
    },
    KeyRow {
        chars: "\\|",
        key: "\\",
        code: "Backslash",
        vk: 220,
    },
    KeyRow {
        chars: ";:",
        key: ";",
        code: "Semicolon",
        vk: 186,
    },
    KeyRow {
        chars: "'\"",
        key: "'",
        code: "Quote",
        vk: 222,
    },
    KeyRow {
        chars: "`~",
        key: "`",
        code: "Backquote",
        vk: 192,
    },
    KeyRow {
        chars: ",<",
        key: ",",
        code: "Comma",
        vk: 188,
    },
    KeyRow {
        chars: ".>",
        key: ".",
        code: "Period",
        vk: 190,
    },
    KeyRow {
        chars: "/?",
        key: "/",
        code: "Slash",
        vk: 191,
    },
    KeyRow {
        chars: "\n",
        key: "Enter",
        code: "Enter",
        vk: 13,
    },
    KeyRow {
        chars: "\t",
        key: "Tab",
        code: "Tab",
        vk: 9,
    },
    KeyRow {
        chars: "\u{1b}",
        key: "Escape",
        code: "Escape",
        vk: 27,
    },
    KeyRow {
        chars: "\u{8}",
        key: "Backspace",
        code: "Backspace",
        vk: 8,
    },
    KeyRow {
        chars: "\u{7f}",
        key: "Delete",
        code: "Delete",
        vk: 46,
    },
    KeyRow {
        chars: "",
        key: "ArrowLeft",
        code: "ArrowLeft",
        vk: 37,
    },
    KeyRow {
        chars: "",
        key: "ArrowUp",
        code: "ArrowUp",
        vk: 38,
    },
    KeyRow {
        chars: "",
        key: "ArrowRight",
        code: "ArrowRight",
        vk: 39,
    },
    KeyRow {
        chars: "",
        key: "ArrowDown",
        code: "ArrowDown",
        vk: 40,
    },
    KeyRow {
        chars: "",
        key: "Home",
        code: "Home",
        vk: 36,
    },
    KeyRow {
        chars: "",
        key: "End",
        code: "End",
        vk: 35,
    },
    KeyRow {
        chars: "",
        key: "PageUp",
        code: "PageUp",
        vk: 33,
    },
    KeyRow {
        chars: "",
        key: "PageDown",
        code: "PageDown",
        vk: 34,
    },
];

/// CDP coordinates of one key (`Input.dispatchKeyEvent`).
struct KeyCoords {
    key: String,
    code: String,
    vk: u32,
    /// Printable chars carry `text` on the rawKeyDown event.
    printable: bool,
}

impl KeyCoords {
    /// Map one char to its key coordinates (US layout); `None` when the char
    /// has no table entry.
    fn for_char(c: char) -> Option<Self> {
        if c.is_ascii_alphabetic() {
            return Some(Self {
                key: c.to_string(),
                code: format!("Key{}", c.to_ascii_uppercase()),
                vk: c.to_ascii_uppercase() as u32,
                printable: true,
            });
        }
        if c.is_ascii_digit() {
            return Some(Self {
                key: c.to_string(),
                code: format!("Digit{c}"),
                vk: c as u32,
                printable: true,
            });
        }
        if let Some(digit) = SHIFTED_DIGIT_SYMBOLS.find(c) {
            let digit = digit as u32;
            return Some(Self {
                key: c.to_string(),
                code: format!("Digit{digit}"),
                vk: 48 + digit,
                printable: true,
            });
        }
        let row = KEY_TABLE.iter().find(|row| row.chars.contains(c))?;
        let printable = !c.is_control();
        Some(Self {
            key: if printable {
                c.to_string()
            } else {
                row.key.to_string()
            },
            code: row.code.to_string(),
            vk: row.vk,
            printable,
        })
    }
}

/// Expand text into the ordered `Input.dispatchKeyEvent` params of `keys`
/// mode (rawKeyDown + keyUp per char; printable chars carry `text` on the
/// down event only). An unmappable char is a tool error naming the gap.
pub(super) fn key_events_for_text(text: &str) -> CoreResult<Vec<Value>> {
    let mut events = Vec::with_capacity(text.len() * 2);
    for c in text.chars() {
        let Some(coords) = KeyCoords::for_char(c) else {
            return Err(tool_err(format!(
                "keys mode cannot type {c:?} (U+{:04X}): no key-descriptor table entry; \
                 use mode \"insert\" for this text",
                c as u32
            )));
        };
        let mut down = json!({
            "type": "rawKeyDown",
            "key": coords.key,
            "code": coords.code,
            "windowsVirtualKeyCode": coords.vk,
        });
        if coords.printable {
            down["text"] = json!(c.to_string());
        }
        events.push(down);
        events.push(json!({
            "type": "keyUp",
            "key": coords.key,
            "code": coords.code,
            "windowsVirtualKeyCode": coords.vk,
        }));
    }
    Ok(events)
}
