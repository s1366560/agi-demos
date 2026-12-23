//! Multilingual (17+ languages) risk classifier and `[U+XXXX]` hidden/bidi
//! character sanitizer matching Opensky `app/controls/cost.js` & `question.js`.

use agistack_opensky_contracts::{DesktopActionDto, RiskCostDto};
use serde::{Deserialize, Serialize};

use super::commands::{is_modifier, is_valid_chord, normalize_shortcut};

mod keywords;
use keywords::{classify_label, contains_word_boundary};

pub type RiskCost = RiskCostDto;

const PRECEDENCE: &[RiskCost] = &[
    RiskCost::Pay,
    RiskCost::Delete,
    RiskCost::Run,
    RiskCost::Send,
    RiskCost::Record,
    RiskCost::Move,
    RiskCost::Agree,
    RiskCost::Unknown,
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskContext {
    #[serde(default)]
    pub control_name: Option<String>,
    #[serde(default)]
    pub control_role: Option<String>,
    #[serde(default)]
    pub foreground_app_id: Option<String>,
    #[serde(default)]
    pub foreground_app_name: Option<String>,
    #[serde(default)]
    pub foreground_window_title: Option<String>,
    #[serde(default)]
    pub browser_url: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskVerdict {
    pub cost: RiskCost,
    pub needs_hand: bool,
    pub sanitized_proposal: String,
}

fn is_hidden_or_bidi(c: char) -> bool {
    let cp = c as u32;
    if c == '\n' {
        return false;
    }
    c.is_control()
        || matches!(
            cp,
            0x00AD
                | 0x034F
                | 0x061C
                | 0x115F
                | 0x1160
                | 0x180E
                | 0x200B..=0x200F
                | 0x2028..=0x202E
                | 0x2060..=0x2069
                | 0x3164
                | 0xFEFF
                | 0xFFA0
                | 0xFFF9..=0xFFFB
                | 0xE0000..=0xE007F
        )
}

/// Normalize Unicode whitespace separators to a single ASCII space while
/// stripping non-whitespace hidden, bidi, zero-width, variation selector,
/// and control characters from classification haystacks so neither invisible
/// char injection nor control-whitespace separators can evade risk detection.
pub(super) fn strip_hidden_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_was_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
            continue;
        }
        if is_hidden_or_bidi(c) || matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF) {
            continue;
        }
        out.push(c);
        last_was_space = false;
    }
    out
}

/// Escape bidi overrides, zero-width formatters, tag characters, and control
/// characters as explicit `[U+XXXX]` tokens so nothing in an approval prompt
/// can be visually spoofed.
pub fn escape_hidden_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden_or_bidi(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

fn app_identity(ctx: &RiskContext) -> String {
    let mut combined = String::new();
    if let Some(id) = &ctx.foreground_app_id {
        combined.push_str(&strip_hidden_chars(id).to_ascii_lowercase());
        combined.push(' ');
    }
    if let Some(name) = &ctx.foreground_app_name {
        combined.push_str(&strip_hidden_chars(name).to_ascii_lowercase());
    }
    combined
}

fn is_terminal_app(ctx: &RiskContext) -> bool {
    let id = app_identity(ctx);
    const TERMS: &[&str] = &[
        "terminal",
        "iterm",
        "warp",
        "ghostty",
        "kitty",
        "alacritty",
        "wezterm",
        "hyper",
        "tabby",
        "cmd.exe",
        "powershell",
        "pwsh",
        "conhost",
        "wsl",
        "bash",
        "putty",
        "mintty",
        "openconsole",
        "vscode",
        "visual studio code",
        "cursor",
        "windsurf",
        "vscodium",
        "zed",
        "jetbrains",
        "idea64",
        "pycharm",
        "webstorm",
        "konsole",
        "xterm",
    ];
    TERMS.iter().any(|t| id.contains(t)) || contains_word_boundary(&id, "code")
}

fn is_password_manager_app(ctx: &RiskContext) -> bool {
    let id = app_identity(ctx);
    const PWM: &[&str] = &[
        "1password",
        "bitwarden",
        "keepass",
        "keepassxc",
        "lastpass",
        "dashlane",
        "enpass",
        "keychain",
        "protonpass",
        "nordpass",
        "roboform",
        "apple.passwords",
    ];
    PWM.iter().any(|p| id.contains(p))
}

fn is_banking_context(ctx: &RiskContext) -> bool {
    let mut hay = String::new();
    if let Some(url) = &ctx.browser_url {
        hay.push_str(&strip_hidden_chars(url).to_ascii_lowercase());
        hay.push(' ');
    }
    if let Some(title) = &ctx.foreground_window_title {
        hay.push_str(&strip_hidden_chars(title).to_ascii_lowercase());
    }
    if hay.trim().is_empty() {
        return false;
    }
    const BANK_TOKENS: &[&str] = &[
        "bank",
        "chase.com",
        "wellsfargo",
        "bankofamerica",
        "citibank",
        "hsbc",
        "paypal",
        "stripe.com",
        "checkout",
        "wire transfer",
        "brokerage",
        "schwab",
        "fidelity",
        "vanguard",
    ];
    BANK_TOKENS.iter().any(|t| hay.contains(t))
}

fn is_messenger_app(ctx: &RiskContext) -> bool {
    let id = app_identity(ctx);
    const MSGS: &[&str] = &[
        "mobilesms",
        "whatsapp",
        "telegram",
        "signal",
        "slack",
        "discord",
        "teams",
        "messenger",
        "wechat",
        "xinwechat",
        "kakao",
        "viber",
        "skype",
        "zoom",
        "lark",
        "feishu",
        "dingtalk",
    ];
    MSGS.iter().any(|m| id.contains(m)) || contains_word_boundary(&id, "line")
}

fn is_mail_app(ctx: &RiskContext) -> bool {
    let id = app_identity(ctx);
    const MAIL: &[&str] = &[
        "apple.mail",
        "outlook",
        "thunderbird",
        "spark",
        "airmail",
        "olk.exe",
    ];
    MAIL.iter().any(|m| id.contains(m))
}

fn is_file_manager_app(ctx: &RiskContext) -> bool {
    let id = app_identity(ctx);
    id.contains("apple.finder") || id.contains("explorer")
}

fn classify_submit(action: &DesktopActionDto, ctx: &RiskContext) -> RiskCost {
    if is_terminal_app(ctx) {
        return RiskCost::Run;
    }
    if is_banking_context(ctx) {
        return RiskCost::Pay;
    }
    if is_messenger_app(ctx) {
        return RiskCost::Send;
    }
    if is_password_manager_app(ctx) {
        return RiskCost::Agree;
    }
    if ctx.foreground_app_id.is_none() && ctx.foreground_app_name.is_none() {
        return RiskCost::Unknown;
    }
    if strip_hidden_chars(&action.effect)
        .trim()
        .eq_ignore_ascii_case("none")
    {
        RiskCost::None
    } else {
        RiskCost::Unknown
    }
}

fn classify_shortcut(action: &DesktopActionDto, ctx: &RiskContext, is_key_hold: bool) -> RiskCost {
    let raw = action.text.as_deref().unwrap_or("");
    let cleaned = strip_hidden_chars(raw);
    let chord = normalize_shortcut(&cleaned);
    if is_key_hold && !chord.contains('+') && is_modifier(&chord) {
        return RiskCost::None;
    }
    if chord == "enter" || chord == "space" {
        return classify_submit(action, ctx);
    }
    if chord == "shift+enter" {
        return RiskCost::None;
    }
    if chord.ends_with("+enter") {
        if is_terminal_app(ctx) {
            return RiskCost::Run;
        }
        if is_banking_context(ctx) {
            return RiskCost::Pay;
        }
        return RiskCost::Send;
    }

    let parts: Vec<&str> = chord.split('+').collect();
    let Some((&key, modifiers)) = parts.split_last() else {
        return RiskCost::Unknown;
    };
    let has_primary = modifiers.contains(&"primary");
    let has_ctrl = modifiers.contains(&"ctrl");
    let has_alt = modifiers.contains(&"alt");
    let has_shift = modifiers.contains(&"shift");
    let has_meta = modifiers.contains(&"meta");
    let primary_like = has_primary || has_ctrl || has_meta;

    // Close-window / close-all-windows / quit / logout / delete chords are always destructive.
    if (key == "w" && primary_like)
        || (key == "q" && primary_like)
        || (key == "f4" && has_alt)
        || (key == "delete" && (has_shift || has_ctrl || has_primary || has_alt))
        || (key == "backspace" && (has_primary || has_ctrl || has_alt))
    {
        return RiskCost::Delete;
    }

    if key == "delete" {
        let darwin = ctx
            .platform
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("darwin"));
        if !darwin && (ctx.foreground_app_id.is_none() || is_file_manager_app(ctx)) {
            return RiskCost::Delete;
        }
        return RiskCost::None;
    }

    if !is_valid_chord(&chord) {
        return RiskCost::Unknown;
    }

    if key == "d" && primary_like && has_shift && is_mail_app(ctx) {
        return RiskCost::Send;
    }
    if key == "v" && primary_like && has_alt {
        return RiskCost::Move;
    }
    if key == "v" && primary_like && !has_alt {
        if is_terminal_app(ctx) {
            return RiskCost::Run;
        }
        if ctx.foreground_app_id.is_none() && ctx.foreground_app_name.is_none() {
            return RiskCost::Unknown;
        }
    }
    RiskCost::None
}

fn declared_effect_cost(effect: &str) -> Option<RiskCost> {
    let cleaned = strip_hidden_chars(effect);
    match cleaned.trim().to_ascii_lowercase().as_str() {
        "none" => None,
        "pay" => Some(RiskCost::Pay),
        "delete" => Some(RiskCost::Delete),
        "run" => Some(RiskCost::Run),
        "send" => Some(RiskCost::Send),
        "record" => Some(RiskCost::Record),
        "move" => Some(RiskCost::Move),
        "agree" => Some(RiskCost::Agree),
        "unknown" => Some(RiskCost::Unknown),
        other => classify_label(other),
    }
}

fn build_sanitized_proposal(action: &DesktopActionDto, ctx: &RiskContext) -> String {
    let mut parts = Vec::new();
    parts.push(escape_hidden_chars(&action.action));
    if let Some(name) = &ctx.control_name {
        parts.push(format!("control \"{}\"", escape_hidden_chars(name)));
    }
    if let Some(text) = &action.text {
        parts.push(format!("text \"{}\"", escape_hidden_chars(text)));
    }
    if let Some(app) = &ctx.foreground_app_name {
        parts.push(format!("in {}", escape_hidden_chars(app)));
    }
    parts.join(" ")
}

/// Classify the risk cost, physical-hand confirmation requirement, and escaped
/// proposal string for a desktop action.
pub fn classify_risk(action: &DesktopActionDto, ctx: &RiskContext) -> RiskVerdict {
    let mut found = Vec::new();
    let kind = action.action.trim().to_ascii_lowercase();
    let is_click = matches!(
        kind.as_str(),
        "click" | "double_click" | "right_click" | "middle_click" | "click_control"
    );
    let is_mutating = is_click
        || matches!(
            kind.as_str(),
            "drag" | "type" | "press" | "key_down" | "key_up"
        );

    if let Some(declared) = declared_effect_cost(&action.effect) {
        found.push(declared);
    }

    let unnamed_click = is_click && ctx.control_name.is_none() && action.control_ref.is_none();
    if is_click {
        if let Some(name) = &ctx.control_name {
            if let Some(label_cost) = classify_label(name) {
                found.push(label_cost);
            }
        } else if unnamed_click {
            // An unnamed coordinate click forces physical-hand review and must
            // never report a contradictory RiskCost::None.
            found.push(RiskCost::Unknown);
        }
    }

    if kind == "press" || kind == "key_down" {
        let key_cost = classify_shortcut(action, ctx, kind == "key_down");
        if key_cost != RiskCost::None {
            found.push(key_cost);
        }
    }

    if kind == "type" {
        if let Some(text) = &action.text {
            if text.contains('\n') || text.contains('\r') {
                let submit_cost = classify_submit(action, ctx);
                if submit_cost != RiskCost::None {
                    found.push(submit_cost);
                }
            }
        }
    }

    let password_mgr = is_mutating && is_password_manager_app(ctx);
    let banking = is_mutating && is_banking_context(ctx);
    if password_mgr {
        found.push(RiskCost::Agree);
    }
    if banking {
        found.push(RiskCost::Pay);
    }

    let cost = PRECEDENCE
        .iter()
        .copied()
        .find(|candidate| found.contains(candidate))
        .unwrap_or(RiskCost::None);

    let needs_hand = matches!(
        cost,
        RiskCost::Pay | RiskCost::Delete | RiskCost::Run | RiskCost::Unknown
    ) || password_mgr
        || banking
        || unnamed_click;

    RiskVerdict {
        cost,
        needs_hand,
        sanitized_proposal: build_sanitized_proposal(action, ctx),
    }
}
