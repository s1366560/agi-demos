//! Multilingual local command phrases (`en`, `zh-CN`, `zh-TW`, `ko`),
//! spoken shortcuts, scroll follow-ups, and number word parsers.

use super::{collapse_spaces, LocalCommand, ScrollFollowUp, MAX_BADGE_NUMBER};

fn allows_zh(locale: &str) -> bool {
    let l = locale.trim().to_ascii_lowercase();
    l.is_empty() || l == "auto" || l.starts_with("zh")
}

fn allows_ko(locale: &str) -> bool {
    let l = locale.trim().to_ascii_lowercase();
    l.is_empty() || l == "auto" || l.starts_with("ko")
}

pub(super) fn parse_english_number(raw: &str) -> Option<u32> {
    let normalized = collapse_spaces(&raw.replace('-', " ")).to_ascii_lowercase();
    if let Ok(num) = normalized.parse::<u32>() {
        return (1..=MAX_BADGE_NUMBER).contains(&num).then_some(num);
    }
    let ones = |s: &str| match s {
        "one" => Some(1),
        "two" => Some(2),
        "three" => Some(3),
        "four" => Some(4),
        "five" => Some(5),
        "six" => Some(6),
        "seven" => Some(7),
        "eight" => Some(8),
        "nine" => Some(9),
        "ten" => Some(10),
        "eleven" => Some(11),
        "twelve" => Some(12),
        "thirteen" => Some(13),
        "fourteen" => Some(14),
        "fifteen" => Some(15),
        "sixteen" => Some(16),
        "seventeen" => Some(17),
        "eighteen" => Some(18),
        "nineteen" => Some(19),
        _ => None,
    };
    if let Some(n) = ones(&normalized) {
        return Some(n);
    }
    let mut parts = normalized.split_whitespace();
    let tens = match parts.next()? {
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        _ => return None,
    };
    let value = match parts.next() {
        None => tens,
        Some(unit) if parts.next().is_none() => {
            let u = ones(unit)?;
            if u > 9 {
                return None;
            }
            tens + u
        }
        Some(_) => return None,
    };
    (1..=MAX_BADGE_NUMBER).contains(&value).then_some(value)
}

fn parse_chinese_number(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if let Ok(num) = trimmed.parse::<u32>() {
        return (1..=MAX_BADGE_NUMBER).contains(&num).then_some(num);
    }
    let digit = |c: char| match c {
        '一' => Some(1),
        '二' | '两' | '兩' => Some(2),
        '三' => Some(3),
        '四' => Some(4),
        '五' => Some(5),
        '六' => Some(6),
        '七' => Some(7),
        '八' => Some(8),
        '九' => Some(9),
        _ => None,
    };
    let chars: Vec<char> = trimmed.chars().collect();
    let value = match chars.as_slice() {
        ['十'] => 10,
        [c] => digit(*c)?,
        ['十', u] => 10 + digit(*u)?,
        [t, '十'] => digit(*t)? * 10,
        [t, '十', u] => digit(*t)? * 10 + digit(*u)?,
        _ => return None,
    };
    (1..=MAX_BADGE_NUMBER).contains(&value).then_some(value)
}

pub(super) fn parse_scroll_followup(
    spoken: &str,
    raw_trimmed: &str,
    locale: &str,
) -> Option<ScrollFollowUp> {
    match spoken {
        "more" | "a little more" | "a bit more" | "scroll a little more" | "scroll more" => {
            return Some(ScrollFollowUp::More);
        }
        "again" | "scroll again" => return Some(ScrollFollowUp::Again),
        "further" | "scroll further" => return Some(ScrollFollowUp::Further),
        "less" | "a little less" | "back a little" => return Some(ScrollFollowUp::Less),
        _ => {}
    }
    if allows_zh(locale) {
        match raw_trimmed {
            "再滚动一点" | "再滑一点" | "再多一点" | "再滾動一點" | "再捲動一點" | "再滑一點"
            | "再多一點" => return Some(ScrollFollowUp::More),
            "再来一次" | "再來一次" => return Some(ScrollFollowUp::Again),
            "再远一点" | "再遠一點" => return Some(ScrollFollowUp::Further),
            "少一点" | "往回一点" | "少一點" | "往回一點" => {
                return Some(ScrollFollowUp::Less);
            }
            _ => {}
        }
    }
    if allows_ko(locale) {
        match raw_trimmed {
            "조금 더" | "더 스크롤" => return Some(ScrollFollowUp::More),
            "다시" => return Some(ScrollFollowUp::Again),
            "더 멀리" => return Some(ScrollFollowUp::Further),
            "조금 덜" => return Some(ScrollFollowUp::Less),
            _ => {}
        }
    }
    None
}

pub(super) fn parse_spoken_shortcut(spoken: &str) -> Option<LocalCommand> {
    let chord = match spoken {
        "new tab" | "open a new tab" | "open new tab" => "primary+t",
        "next tab" | "go to next tab" | "switch to next tab" | "go to the next tab" => "ctrl+tab",
        "previous tab"
        | "go to previous tab"
        | "switch to previous tab"
        | "go to the previous tab" => "ctrl+shift+tab",
        "last tab" | "go to last tab" | "switch to last tab" | "go to the last tab" => "primary+9",
        "reopen closed tab" | "reopen the last tab" => "primary+shift+t",
        "address bar" | "select the address bar" | "focus the address bar" => "primary+l",
        "find on page" | "find on this page" => "primary+f",
        "zoom in" => "primary+=",
        "zoom out" => "primary+-",
        "reset zoom" | "actual size" => "primary+0",
        "page down" => "pagedown",
        "page up" => "pageup",
        "select all" => "primary+a",
        "copy selection" | "copy the selection" | "copy selected text" => "primary+c",
        "go back" => "primary+[",
        "go forward" => "primary+]",
        _ => {
            if let Some(num) = spoken
                .strip_prefix("go to tab ")
                .or_else(|| spoken.strip_prefix("switch to tab "))
                .or_else(|| spoken.strip_prefix("tab "))
            {
                if num.len() == 1 && matches!(num.as_bytes()[0], b'1'..=b'9') {
                    return Some(LocalCommand::Press {
                        chord: format!("primary+{num}"),
                    });
                }
            }
            if let Some(dir) = spoken
                .strip_prefix("press the ")
                .or_else(|| spoken.strip_prefix("press "))
            {
                let dir = dir
                    .strip_suffix(" arrow key")
                    .or_else(|| dir.strip_suffix(" arrow"));
                if let Some(d @ ("left" | "right" | "up" | "down")) = dir {
                    return Some(LocalCommand::Press {
                        chord: d.to_string(),
                    });
                }
            }
            return None;
        }
    };
    Some(LocalCommand::Press {
        chord: chord.to_string(),
    })
}

pub(super) fn parse_multilingual_phrases(raw_trimmed: &str, locale: &str) -> Option<LocalCommand> {
    if allows_zh(locale) {
        match raw_trimmed {
            "停止" | "停止聆听" | "停止聆聽" | "停" => return Some(LocalCommand::Stop),
            "向下滚动" | "往下滚动" | "往下滚" | "下滑" | "往下滑" | "向下滾動" | "往下滾動"
            | "向下捲動" | "往下捲動" => return Some(LocalCommand::Scroll { dy: 600 }),
            "向上滚动" | "往上滚动" | "往上滚" | "上滑" | "往上滑" | "向上滾動" | "往上滾動"
            | "向上捲動" | "往上捲動" => return Some(LocalCommand::Scroll { dy: -600 }),
            "打开计算器" | "打開計算器" | "打開計算機" | "開啟計算機" => {
                return Some(LocalCommand::Open {
                    target: "calculator".into(),
                });
            }
            "打开浏览器" | "打開瀏覽器" | "開啟瀏覽器" => {
                return Some(LocalCommand::Open {
                    target: "browser".into(),
                });
            }
            "打开设置" | "打開設定" | "開啟設定" => {
                return Some(LocalCommand::Open {
                    target: "settings".into(),
                });
            }
            "打开文件" | "打開檔案" => {
                return Some(LocalCommand::Open {
                    target: "files".into(),
                });
            }
            "显示编号" | "顯示編號" => return Some(LocalCommand::ShowNumbers),
            "隐藏编号" | "隱藏編號" => return Some(LocalCommand::HideNumbers),
            "截屏" | "截图" | "截圖" | "螢幕截圖" => {
                return Some(LocalCommand::Screenshot)
            }
            "使用这个窗口" | "使用此窗口" | "使用這個視窗" => {
                return Some(LocalCommand::UseThisWindow);
            }
            "检查电脑" | "检查我的电脑" | "檢查電腦" | "檢查我的電腦" => {
                return Some(LocalCommand::CheckMyComputer);
            }
            "按向左键" | "按下向左键" | "按向左鍵" | "按下向左鍵" => {
                return Some(LocalCommand::Press {
                    chord: "left".into(),
                });
            }
            "按向右键" | "按下向右键" | "按向右鍵" | "按下向右鍵" => {
                return Some(LocalCommand::Press {
                    chord: "right".into(),
                });
            }
            "按向上键" | "按下向上键" | "按向上鍵" | "按下向上鍵" => {
                return Some(LocalCommand::Press { chord: "up".into() });
            }
            "按向下键" | "按下向下键" | "按向下鍵" | "按下向下鍵" => {
                return Some(LocalCommand::Press {
                    chord: "down".into(),
                });
            }
            _ => {}
        }
        let lower_zh = raw_trimmed.to_ascii_lowercase();
        for prefix in ["打开", "打開", "开启", "開啟"] {
            if let Some(rest) = lower_zh.strip_prefix(prefix) {
                if matches!(rest.trim(), "chrome" | "google chrome") {
                    return Some(LocalCommand::Open {
                        target: "chrome".into(),
                    });
                }
            }
        }
        for prefix in ["点击编号", "點擊編號"] {
            if let Some(rest) = raw_trimmed.strip_prefix(prefix) {
                if let Some(number) = parse_chinese_number(rest) {
                    return Some(LocalCommand::ClickNumber { number });
                }
            }
        }
        for prefix in ["录屏", "錄影"] {
            if let Some(rest) = raw_trimmed.strip_prefix(prefix) {
                let digits = rest.trim().trim_end_matches('秒').trim();
                if let Ok(seconds) = digits.parse::<u8>() {
                    if (1..=15).contains(&seconds) {
                        return Some(LocalCommand::Record { seconds });
                    }
                }
            }
        }
    }

    if allows_ko(locale) {
        match raw_trimmed {
            "중지" | "듣기 중지" | "멈춰" | "그만" => return Some(LocalCommand::Stop),
            "아래로 스크롤" | "아래로 스크롤해 줘" | "아래로 스크롤해줘" => {
                return Some(LocalCommand::Scroll { dy: 600 });
            }
            "위로 스크롤" | "위로 스크롤해 줘" | "위로 스크롤해줘" => {
                return Some(LocalCommand::Scroll { dy: -600 });
            }
            "계산기 열어 줘" | "계산기 열어줘" | "계산기를 열어줘" => {
                return Some(LocalCommand::Open {
                    target: "calculator".into(),
                });
            }
            "브라우저 열어 줘" | "브라우저 열어줘" => {
                return Some(LocalCommand::Open {
                    target: "browser".into(),
                });
            }
            "크롬 열어줘" | "크롬 열어 줘" => {
                return Some(LocalCommand::Open {
                    target: "chrome".into(),
                });
            }
            "번호 표시" | "번호 보여줘" => return Some(LocalCommand::ShowNumbers),
            "번호 숨기기" | "번호 숨겨줘" => return Some(LocalCommand::HideNumbers),
            "스크린샷" => return Some(LocalCommand::Screenshot),
            "이 창 사용" => return Some(LocalCommand::UseThisWindow),
            "컴퓨터 점검" | "내 컴퓨터 확인" => {
                return Some(LocalCommand::CheckMyComputer)
            }
            _ => {}
        }
        if let Some(rest) = raw_trimmed.strip_prefix("번호 ") {
            if let Some(num_str) = rest.strip_suffix(" 클릭") {
                if let Ok(number) = num_str.trim().parse::<u32>() {
                    if (1..=MAX_BADGE_NUMBER).contains(&number) {
                        return Some(LocalCommand::ClickNumber { number });
                    }
                }
            }
        }
        if let Some(rest) = raw_trimmed.strip_suffix("번 클릭") {
            if let Ok(number) = rest.trim().parse::<u32>() {
                if (1..=MAX_BADGE_NUMBER).contains(&number) {
                    return Some(LocalCommand::ClickNumber { number });
                }
            }
        }
        if let Some(rest) = raw_trimmed.strip_prefix("화면 녹화") {
            let digits = rest.trim().trim_end_matches('초').trim();
            if let Ok(seconds) = digits.parse::<u8>() {
                if (1..=15).contains(&seconds) {
                    return Some(LocalCommand::Record { seconds });
                }
            }
        }
    }
    None
}
