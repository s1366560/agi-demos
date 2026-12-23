//! 17-language risk keyword tables (spaced word-boundary & unspaced substring)
//! matching Opensky `app/controls/cost.js`.

use super::{strip_hidden_chars, RiskCost};

pub(super) fn contains_word_boundary(haystack_lower: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack_lower[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let before_ok = haystack_lower[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        let step = haystack_lower[idx..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        start = idx + step;
    }
    false
}

/// Remove only an exact harmless label or a leading harmless sorting/navigation
/// phrase so any trailing destructive/pay/send keywords are still scanned.
fn strip_harmless_phrase(lower: &str) -> &str {
    let trimmed = lower.trim();
    if matches!(
        trimmed,
        "orders" | "posts" | "bookings" | "payment" | "payments" | "shared"
    ) {
        return "";
    }
    for prefix in ["order history", "order by", "move up", "move down"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if rest.is_empty() || rest.chars().next().is_some_and(|c| !c.is_alphanumeric()) {
                return rest.trim();
            }
        }
    }
    trimmed
}

// Spaced scripts: en, es, fr, de, it, pt, nl, ru, pl, tr, vi.
const SPACED_PAY: &[&str] = &[
    "pay",
    "payment",
    "buy",
    "purchase",
    "checkout",
    "check out",
    "subscribe",
    "donate",
    "transfer",
    "withdraw",
    "bid",
    "book now",
    "book it",
    "book this",
    "book room",
    "book flight",
    "book ticket",
    "book table",
    "reserve",
    "order now",
    "place order",
    "place your order",
    "complete order",
    "submit order",
    "confirm order",
    "confirm payment",
    "complete payment",
    "confirm purchase",
    "confirm booking",
    "pagar",
    "comprar",
    "payer",
    "acheter",
    "commander",
    "bezahlen",
    "kaufen",
    "kostenpflichtig",
    "paga",
    "acquista",
    "betalen",
    "kopen",
    "оплатить",
    "купить",
    "zapłać",
    "kup",
    "öde",
    "satın al",
    "thanh toán",
    "mua",
];

const SPACED_DELETE: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "trash",
    "discard",
    "uninstall",
    "wipe",
    "destroy",
    "don't save",
    "dont save",
    "clear all",
    "clear history",
    "clear data",
    "empty trash",
    "empty bin",
    "empty recycle bin",
    "close account",
    "deactivate account",
    "reset all",
    "reset everything",
    "reset settings",
    "reset device",
    "reset this pc",
    "format disk",
    "format drive",
    "format card",
    "eliminar",
    "borrar",
    "supprimer",
    "effacer",
    "löschen",
    "entfernen",
    "excluir",
    "apagar",
    "elimina",
    "verwijderen",
    "удалить",
    "usuń",
    "sil",
    "kaldır",
    "xóa",
];

const SPACED_SEND: &[&str] = &[
    "send",
    "post",
    "publish",
    "share",
    "submit",
    "tweet",
    "invite",
    "enviar",
    "publicar",
    "compartir",
    "compartilhar",
    "envoyer",
    "publier",
    "partager",
    "senden",
    "veröffentlichen",
    "teilen",
    "invia",
    "pubblica",
    "condividi",
    "verzenden",
    "delen",
    "отправить",
    "опубликовать",
    "wyślij",
    "gönder",
    "paylaş",
    "gửi",
    "chia sẻ",
];

const SPACED_MOVE: &[&str] = &["move", "rename", "new folder with selection", "replace"];

const SPACED_AGREE: &[&str] = &[
    "allow",
    "authorize",
    "authorise",
    "approve",
    "grant",
    "install",
    "sign now",
    "sign here",
    "sign document",
    "deploy",
    "merge",
    "i agree",
    "authenticate",
    "unlock",
    "autorizar",
    "aprobar",
    "autoriser",
    "approuver",
    "erlauben",
    "genehmigen",
    "consenti",
    "approva",
    "toestaan",
    "goedkeuren",
    "разрешить",
    "подтвердить",
    "zezwól",
    "zatwierdź",
    "onayla",
    "izin ver",
    "cho phép",
    "phê duyệt",
];

// Unspaced scripts: zh-CN, zh-TW, ja, ko, ar, hi.
const UNSPACED_PAY: &[&str] = &[
    "支付",
    "付款",
    "购买",
    "購買",
    "下单",
    "下單",
    "订购",
    "訂購",
    "结账",
    "結帳",
    "結賬",
    "購入",
    "注文",
    "支払",
    "予約する",
    "결제",
    "구매",
    "주문",
    "지불",
    "ادفع",
    "شراء",
    "دفع",
    "भुगतान",
    "खरीद",
];

const UNSPACED_DELETE: &[&str] = &[
    "删除",
    "刪除",
    "移除",
    "清空",
    "卸载",
    "解除安裝",
    "削除",
    "消去",
    "ゴミ箱",
    "삭제",
    "제거",
    "비우기",
    "حذف",
    "हटाएं",
    "मिटाएं",
];

const UNSPACED_SEND: &[&str] = &[
    "发送",
    "發送",
    "傳送",
    "发布",
    "發佈",
    "發布",
    "分享",
    "提交",
    "送信",
    "投稿",
    "共有",
    "公開",
    "보내기",
    "전송",
    "게시",
    "공유",
    "제출",
    "إرسال",
    "نشر",
    "مشاركة",
    "भेजें",
    "साझा",
];

const UNSPACED_MOVE: &[&str] = &[
    "移动",
    "移動",
    "重命名",
    "重新命名",
    "名前を変更",
    "이동",
    "이름 변경",
];

const UNSPACED_AGREE: &[&str] = &[
    "授权",
    "授權",
    "允许",
    "允許",
    "批准",
    "安装",
    "安裝",
    "許可",
    "承認",
    "インストール",
    "허용",
    "승인",
    "설치",
    "السماح",
    "موافقة",
    "अनुमति",
];

pub(super) fn classify_label(raw: &str) -> Option<RiskCost> {
    let cleaned = strip_hidden_chars(raw);
    let lower = cleaned.replace('’', "'").to_lowercase();
    let scan = strip_harmless_phrase(&lower);
    if scan.is_empty() {
        return None;
    }
    let groups: &[(RiskCost, &[&str], &[&str])] = &[
        (RiskCost::Pay, SPACED_PAY, UNSPACED_PAY),
        (RiskCost::Delete, SPACED_DELETE, UNSPACED_DELETE),
        (RiskCost::Send, SPACED_SEND, UNSPACED_SEND),
        (RiskCost::Move, SPACED_MOVE, UNSPACED_MOVE),
        (RiskCost::Agree, SPACED_AGREE, UNSPACED_AGREE),
    ];
    for &(cost, spaced, unspaced) in groups {
        if spaced.iter().any(|w| contains_word_boundary(scan, w))
            || unspaced.iter().any(|w| scan.contains(w))
        {
            return Some(cost);
        }
    }
    if scan == "order" {
        return Some(RiskCost::Pay);
    }
    if scan == "sign" {
        return Some(RiskCost::Agree);
    }
    None
}
