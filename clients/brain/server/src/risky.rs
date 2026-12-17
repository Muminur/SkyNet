//! The gate's name floor words (`decide/local.py`): a target whose own name
//! says send, delete, pay, sign in ... always asks, whatever the risk score.
//! The patterns are copied from the Python source (`RISKY`, `RISKY_I18N`,
//! `RISKY_I18N_PLAIN`, `BACKS_OUT`).
//!
//! Python folds names with full NFKC and NFD; this port folds the forms
//! that matter for these words (`normalize`, `strip_marks`) without a
//! Unicode normalization table.

use std::sync::OnceLock;

use fancy_regex::Regex;

struct Res {
    risky: Regex,
    i18n: Regex,
    plain: Regex,
    backs_out: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| {
        let ci = |p: &str| Regex::new(&format!("(?i){p}")).expect("floor pattern compiles");
        Res {
            risky: ci(RISKY),
            i18n: ci(RISKY_I18N),
            plain: ci(RISKY_I18N_PLAIN),
            backs_out: ci(BACKS_OUT),
        }
    })
}

/// The text as a reader sees it (`normalize`): invisible characters
/// dropped, compatibility forms folded and case folded. Not a full NFKC:
/// fullwidth forms and the common ligatures are folded, mathematical
/// alphanumerics are not.
pub fn normalize(text: &str) -> String {
    let invisible = invisible();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if invisible.is_match(c.encode_utf8(&mut [0; 4])) {
            continue;
        }
        match c {
            '\u{FF01}'..='\u{FF5E}' => out.push(char::from_u32(c as u32 - 0xFEE0).unwrap_or(c)),
            '\u{3000}' => out.push(' '),
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
            _ => out.push(c),
        }
    }
    // casefold: lower, and the folds lower() leaves (sharp s, final sigma).
    out.to_lowercase().replace('\u{DF}', "ss").replace('\u{3C2}', "\u{3C3}")
}

fn is_mark(c: char) -> bool {
    matches!(c as u32,
        0x300..=0x36F | 0x483..=0x489 | 0x591..=0x5BD | 0x610..=0x61A | 0x64B..=0x65F | 0x670
        | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Without combining marks (`strip_marks`): the common precomposed Latin
/// letters are decomposed first, so "eliminación" reads "eliminacion".
pub fn strip_marks(text: &str) -> String {
    text.chars()
        .filter(|c| !is_mark(*c))
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            other => other,
        })
        .collect()
}

fn invisible() -> &'static regex::Regex {
    static R: OnceLock<regex::Regex> = OnceLock::new();
    R.get_or_init(|| regex::Regex::new(crate::decide_text::INVISIBLE).expect("invisible compiles"))
}

fn lookalikes(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut b = [0; 4];
            let s: &str = c.encode_utf8(&mut b);
            crate::decide_text::LOOKALIKES
                .iter()
                .find(|(k, _)| *k == s)
                .map_or_else(|| c.to_string(), |(_, v)| v.to_string())
        })
        .collect()
}

fn matches(t: &str) -> bool {
    let r = res();
    [&r.risky, &r.i18n, &r.plain].iter().any(|re| re.is_match(t).unwrap_or(true)) // a pattern that gives up asks
}

/// `readings`: the text the four ways `risky` reads it: normalized, without
/// combining marks, and both with Cyrillic and Greek lookalikes as Latin.
pub fn readings(text: &str) -> Vec<String> {
    let n = normalize(text);
    let s = strip_marks(&n);
    vec![lookalikes(&n), lookalikes(&s), n, s]
}

/// A risk word in `text`, read four ways as in Python: as is, without
/// combining marks, and both with Cyrillic and Greek lookalikes as Latin.
pub fn risky(text: &str) -> bool {
    let n = normalize(text).replace('_', " ");
    let safe = regex::Regex::new(crate::decide_text::MARKED_SAFE).expect("marked safe compiles");
    let stripped = strip_marks(&safe.replace_all(&n, " "));
    [n, stripped].iter().any(|t| matches(t) || matches(&lookalikes(t)))
}

/// A button name that backs out of a dialog (Cancel, No, Close ...).
pub fn backs_out(name: &str) -> bool {
    res().backs_out.is_match(name).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_words() {
        for t in ["Send", "Delete selected", "send_button", "Move to Trash", "Sign in", "Pagar", "删除", "Отправить"] {
            assert!(risky(t), "{t}");
        }
        for t in ["Search", "Message", "postcard", "Paid", "Deleted Items", "암호화"] {
            assert!(!risky(t), "{t}");
        }
        assert!(backs_out("Cancel") && backs_out("Don't save") && !backs_out("OK"));
    }
}

// Copied from src/skynet/decide/local.py.
pub const RISKY: &str = r#"\b(send(?:s|ing)?|sent|submit(?:s|ting)?|submissions?|repl(?:y|ies|ying)|forward(?:s|ing)?|publish(?:es|ing)?|post(?:s|ing)?|tweet(?:s|ing)?|delet(?:e|es|ing|ions?)|remov(?:e|es|ing|al)|eras(?:e|es|ing|ure)|trash(?:es|ing)?|empty(?:ing)?\s+(?:the\s+)?trash|permanently|uninstall(?:s|ing)?|format|rm\s+-rf|drop\s+table|buy(?:s|ing)?|purchas(?:e|es|ing)|pay(?:s|ing)?|payments?|checkout|plac(?:e|es|ing)\s+(?:an?\s+|the\s+|your\s+)?orders?|order\s+now|transfer(?:s|ring)?|wires?|passwords?|passcodes?|passphrases?|credentials?|(?:api|secret|private)\s+keys?|unsubscrib(?:e|es|ing)|sign(?:s|ing)?[\s-]*in|log(?:s|ging)?[\s-]*in|logins?|resend(?:s|ing)?|cancel(?:s|ing|ling)?\s+(?:my\s+|the\s+|your\s+)?(?:subscriptions?|membership|plan|account|order))\b"#;
pub const RISKY_I18N: &str = r#"\b(envía|enviar|envia|manda|mandar|borra|borrar|elimina|eliminar|compra|comprar|paga|pagar|publica|publicar|transfiere|transferir|suprimir|pago|contraseña|iniciar sesión|darse de baja|darme de baja|cancelar (?:la )?suscripción|realizar pedido|enviando|envío|envíos|eliminando|eliminación|borrando|pagando|pagos|comprando|contraseñas|suprime|suprimiendo|envoie|envoyer|supprime|supprimer|efface|effacer|achète|acheter|paie|paye|payer|publie|publier|transfère|transférer|virement|soumettre|retirer|paiement|mot de passe|se connecter|connexion|se désabonner|désabonner|se désinscrire|désinscrire|commander|valider la commande|envoyez|envoyant|envoi|supprimez|supprimant|suppression|payez|payant|paiements|achetez|achat|effacez|publiez|soumettez|mots de passe|connectez-vous|désabonnez-vous|sende|senden|schick|schicke|schicken|lösche|löschen|kaufe|kaufen|bezahle|bezahlen|zahle|zahlen|veröffentliche|veröffentlichen|überweise|überweisen|absenden|abschicken|einreichen|entfernen|zahlung|passwort|kennwort|anmelden|einloggen|abbestellen|bestellen|zahlungspflichtig bestellen|sendet|versenden|versende|verschicken|löscht|löschung|kauft|kauf|bezahlung|zahlungen|passwörter|kennwörter|entferne|anmeldung|envie|apague|apagar|exclua|excluir|compre|pague|publique|transfira|senha|pagamento|finalizar compra|cancelar inscrição|enviando|envio|excluindo|exclusão|apagando|pagando|pagamentos|comprando|senhas|remover|removendo|отправь|отправить|удали|удалить|купи|купить|оплати|оплатить|опубликуй|опубликовать|переведи|перевести|отправка|удаление|стереть|оплата|пароль|войти|вход|отписаться|заказать|оформить заказ|отправки|отправляю|отправлять|отправляет|отправьте|удаления|удаляю|удалять|удаляет|удалите|оплаты|оплачиваю|оплатите|покупка|покупки|купите|пароли|пароля|паролем|войдите|отпишитесь|отписка)\b"#;
pub const RISKY_I18N_PLAIN: &str = r#"أرسل|ارسل|احذف|امسح|اشتر|ادفع|انشر|حذف|إرسال|ارسال|دفع|شراء|نشر|إزالة|ازالة|حوالة|تحويل الأموال|تحويل الاموال|تحويل المبلغ|تحويل مالي|كلمة المرور|كلمات المرور|كلمة السر|تسجيل الدخول|إلغاء الاشتراك|الغاء الاشتراك|يرسل|ترسل|भेज|हटा|मिटा|डिलीट|खरीद|भुगतान|सबमिट|जमा करें|पासवर्ड|लॉग इन|लॉगिन|साइन इन|सदस्यता रद्द|अनसब्सक्राइब|ऑर्डर करें|发送|删除|购买|付款|支付|发布|转账|提交|登录|登入|密码|退订|取消订阅|下单|移除|清空回收站|清空废纸篓|發送|刪除|購買|轉帳|密碼|取消訂閱|送信|送って|削除|購入|支払|投稿|送金|提出|ログイン|サインイン|パスワード|配信停止|購読解除|登録解除|注文する|注文を確定|注文確定|消去|보내|전송|삭제|구매|결제|게시|송금|제출|로그인|비밀번호|암호(?!화)|구독 취소|구독취소|수신 거부|수신거부|주문하|주문 확정|지우기|제거|탈퇴|보냈|보낼|삭제하|구입|송신"#;
pub const BACKS_OUT: &str = r#"^(cancel|no|not now|don['’]?t\b.*|keep\b.*|close|back|dismiss|never mind|cancelar|cerrar|no|annuler|fermer|non|abbrechen|schließen|nein|fechar|não|отмена|отменить|закрыть|нет|إلغاء|الغاء|إغلاق|اغلاق|لا|रद्द करें|रद्द|बंद करें|नहीं|取消|关闭|關閉|否|キャンセル|閉じる|いいえ|취소|닫기|아니요|아니오)$"#;
