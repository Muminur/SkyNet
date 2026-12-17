//! The safety gate as the session runs it (`safety/gate.py` SafetyGate and
//! `server/dispatch.py` WireGate). The pure rules (hard deny text, key
//! combinations, which lines get a risk check) are `skynet-gate`; this
//! module adds the risk score from the decider, the name floor, the order
//! of verdicts and the line typed since the last Return.
//!
//! The fast path (`press #N` / `type #N` on an ordinary named text field,
//! without a decider call) is here; the deny and "starts another agent"
//! rules on typed text are `skynet_gate::Rules::text_rules`.

use std::collections::BTreeSet;

use skynet_gate::rules::{
    CHORD_MODIFIERS, LINE_BREAKS, Rules, TEXT_VERBS, has_line_break, is_focus_key, reported_held, typed_key,
};
use skynet_gate::{Action, Platform};
use skynet_lines::Command;
use skynet_lines::commands::{NAME_KEYS, element_name, quote};
use skynet_lines::elements::element_role;
use serde_json::{Map, Value};

use crate::decider::{DecideError, Decider, LocalDecider, normalized_score, risk};
use crate::provider::Image;
use std::time::Duration;
use crate::risky::{backs_out, readings, risky};

pub const TYPED_LINE_CAP: usize = 4000;
pub const TYPED_LINE_NOTE: &str = " (the whole typed line)";
const RETURN_CHORDS: &[&[&str]] = &[&["control", "m"], &["control", "j"]];

/// Verbs whose line names a table element (`press #3`, `type #3 "x"`).
pub fn element_ref_verb(verb: &str) -> bool {
    matches!(verb, "el_press" | "el_type" | "el_focus" | "el_point")
        || (skynet_lines::draw::is_any_draw_verb(verb) && verb.starts_with("el_"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub action: Action,
    pub reason: String,
    pub risk: Option<f64>,
    pub backend: String,
    /// Allowed by the fast path, without a decider call.
    pub fast: bool,
}

impl Verdict {
    pub fn new(action: Action, reason: impl Into<String>) -> Verdict {
        Verdict {
            action,
            reason: reason.into(),
            risk: None,
            backend: String::new(),
            fast: false,
        }
    }

    fn keeping(&self, action: Action, reason: impl Into<String>) -> Verdict {
        Verdict {
            action,
            reason: reason.into(),
            risk: self.risk,
            backend: self.backend.clone(),
            fast: false,
        }
    }
}

/// The parts of a parsed line the rules read.
pub fn rule_command(cmd: &Command) -> skynet_gate::Command {
    let a = &cmd.args;
    skynet_gate::Command {
        verb: cmd.verb.clone(),
        text: a.get("text").and_then(Value::as_str).map(str::to_string),
        keys: a
            .get("keys")
            .and_then(Value::as_array)
            .map(|k| k.iter().filter_map(Value::as_str).map(str::to_string).collect()),
        key: a.get("key").and_then(Value::as_str).map(str::to_string),
        modifier: a.get("modifier").and_then(Value::as_bool),
    }
}

/// The table element a line names, if any.
pub fn command_element(cmd: &Command) -> Option<&Map<String, Value>> {
    if !element_ref_verb(&cmd.verb) {
        return None;
    }
    cmd.args.get("element").and_then(Value::as_object)
}

fn text_of(el: &Map<String, Value>, k: &str) -> String {
    el.get(k).and_then(Value::as_str).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// `button "Send"`; an unnamed element by its nearest named ancestor.
pub fn element_describe(el: &Map<String, Value>) -> String {
    let name = element_name(&Value::Object(el.clone()));
    let role = element_role(el);
    if !name.is_empty() {
        let short: String = name.chars().take(80).collect();
        return format!("{role} {}", quote(&short));
    }
    let ancestor = text_of(el, "ancestor");
    if !ancestor.is_empty() {
        let short: String = ancestor.chars().take(80).collect();
        return format!("{role} in {}", quote(&short));
    }
    role
}

/// Every name the element goes by, for the name floor.
pub fn element_names(el: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = NAME_KEYS.iter().map(|k| text_of(el, k)).filter(|s| !s.is_empty()).collect();
    if out.is_empty() {
        let a = text_of(el, "ancestor");
        if !a.is_empty() {
            out.push(a);
        }
    }
    out
}

pub fn element_dialog(el: &Map<String, Value>) -> String {
    text_of(el, "dialog")
}

/// Space or Return reaching whatever has focus: the key, or typed text with
/// a space or a line break.
pub fn presses_focus(cmd: &skynet_gate::Command) -> bool {
    if is_focus_key(cmd) {
        return true;
    }
    TEXT_VERBS.contains(&cmd.verb.as_str())
        && cmd.text.as_deref().is_some_and(|t| t.contains(' ') || has_line_break(t))
}

fn is_cc(c: char) -> bool {
    (c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32))
}

/// Where typed text can first move focus out of the field, or None.
pub fn leaves_field_at(text: &str) -> Option<usize> {
    text.chars().position(|c| !LINE_BREAKS.contains(&c) && is_cc(c))
}

fn tab_then_press(text: &str) -> bool {
    match leaves_field_at(text) {
        Some(i) => {
            let rest: String = text.chars().skip(i).collect();
            rest.contains(' ') || has_line_break(&rest)
        }
        None => false,
    }
}

/// Why the action asks whatever the score, or "".
pub fn floor(cmd: &Command, under: &str, targets: &[Map<String, Value>]) -> String {
    if !under.is_empty() && risky(under) {
        return format!("target is {under}");
    }
    let els: Vec<&Map<String, Value>> = match command_element(cmd) {
        Some(el) => vec![el],
        None => targets.iter().collect(),
    };
    for el in els {
        if element_names(el).iter().any(|n| risky(n)) {
            return format!("target is {}", element_describe(el));
        }
        let dialog = element_dialog(el);
        if !dialog.is_empty() && risky(&dialog) && !backs_out(&element_name(&Value::Object(el.clone()))) {
            let short: String = dialog.chars().take(80).collect();
            return format!("target is {} in dialog {}", element_describe(el), quote(&short));
        }
    }
    String::new()
}

fn unside(k: &str) -> String {
    match k.strip_prefix("right") {
        Some(rest) if k != "right" => rest.to_string(),
        _ => k.to_string(),
    }
}

// ------------------------------------------------------------------ fast path

/// The roles the fast path may act on: ordinary text and search fields
/// (`FAST_INPUT_ROLES`). Text areas (documents, terminals, editors) and
/// combo boxes are left out.
pub const FAST_INPUT_ROLES: &[&str] = &["AXTextField", "AXSearchField"];
pub const FAST_VERBS: &[&str] = &["el_press", "el_type"];
/// A fast line goes to the client with `ax_only`: if the field refuses AX
/// focus, the client refuses the line with this error instead of clicking
/// or typing at the element's centre, and the brain checks it the normal way.
pub const AX_FOCUS_FAILED: &str = "ax_focus_failed";

// Names of fields that take credentials, payment, identity or recovery
// details (`SENSITIVE_FIELD`), copied from src/skynet/safety/gate.py.
const SENSITIVE_LATIN: &str = concat!(
    "pass|pwd|kennw|wachtw|hasł|hasl|contrase|senha|mot de passe|mdp|parola|",
    "user|benutzer|utilisateur|usuari|utilizador|utente|gebruiker|użytkown|uzytkown|nutzer|",
    "login|log in|logon|sign in|signin|anmeld|einlogg|identifiant|connexion|inloggen|accedi|",
    "mail|courriel|correo|account|konto|compte|cuenta|conta|conto|rekening|",
    "card|karte|karten|carte|tarjeta|cartão|cartao|carta|kaart|karta|karty|",
    "cvv|cvc|csc|cvn|cid|cryptogramme|prüfziffer|pruefziffer|iban|swift|routing|sort code|bank|",
    "code|codice|código|codigo|kod|otp|one-time|one time|einmal|",
    "verif|bestätig|bestatig|vérif|weryfik|controll|",
    "secur|sécur|segur|sicher|sicur|beveilig|bezpiecz|",
    "token|secret|geheim|segredo|secreto|private|privat|privé|privad|",
    "seed|recover|recuper|récupér|wiederherst|herstel|odzysk|ripristin|phrase|mnemonic|wallet|",
    "expir|ablauf|gültig|gultig|verval|vencim|caducid|validade|scadenz|ważno|wazno|",
    "valid thru|valid until|mm/yy|mm / yy|mm/aa|mm/jj|",
    "holder|inhaber|titulaire|titular|titolare|kaarthouder|posiadacz|",
    "digit|ziffer|chiffre|dígito|digito|cifra|cijfer|cyfr|",
    "phone|telefon|téléphone|teléfono|telefone|telefoon|mobil|handy|cell|",
    "address|adress|adresse|direcci|endereç|endereco|indirizz|adres|",
    "birth|geburt|naissance|nacimiento|nascimento|urodz|",
    "passport|passeport|pasaporte|reisepass|paszport|",
    "social security|ssn|steuer|fiscal|tax|nif|cpf|dni|pesel|",
    "number|nummer|numéro|número|numero|numer|",
    "credit|crédit|crédito|kredit|debit|débit|billing|payment|zahlung|paiement|pago|pagamento|pagament|płatn|platn|",
    "auth|2fa|mfa|two-factor|two factor|",
    "clave|sifre|şifre|sandi|losenord|lösenord|salasana|heslo|jelsz|mat khau|mật khẩu|",
    "kart|kartu|thẻ|blz|maiden|answer|respuesta|antwort|reponse|réponse",
);
const SENSITIVE_OTHER: &str = concat!(
    "карт|код|пароль|парол|пин|пошт|пользоват|логин|учетн|учётн|почт|счет|счёт|банк|телефон|адрес|номер|",
    "подтвержд|провер|безопасн|срок|действ|держател|владел|восстанов|фраз|секрет|ключ|оплат|платеж|платёж|",
    "بطاق|رمز|كود|كلمة المرور|كلمة السر|مستخدم|حساب|بريد|هاتف|جوال|عنوان|رقم|تحقق|أمان|امان|انتهاء|",
    "صلاحية|حامل|سري|استرداد|استعادة|عبارة|مفتاح|دفع|",
    "कार्ड|कोड|पासवर्ड|उपयोगकर्ता|यूज़र|यूजर|पिन|खाता|ईमेल|फ़ोन|फोन|मोबाइल|पता|नंबर|संख्या|सत्यापन|",
    "सुरक्षा|समाप्ति|धारक|ओटीपी|पुनर्प्राप्ति|वाक्यांश|",
    "卡|码|碼|密|用户|用戶|帐|账|帳|户|戶|邮|郵|电话|電話|手机|手機|地址|号|號|验证|驗證|安全|",
    "有效期|持卡|助记|助記|恢复|恢復|私钥|私鑰|支付|",
    "カード|コード|パスワード|ユーザ|暗証|口座|メール|携帯|住所|番号|認証|確認|セキュリティ|有効期限|",
    "名義|秘密|復元|リカバリ|シード|フレーズ|",
    "카드|코드|비밀번호|암호|사용자|아이디|계좌|이메일|메일|전화|휴대|주소|번호|인증|확인|보안|유효|만료|",
    "소유자|명의|복구|시드|문구|비밀",
);

fn sensitive_field() -> &'static skynet_pycompat::re::PyRe {
    static RE: std::sync::OnceLock<skynet_pycompat::re::PyRe> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        skynet_pycompat::re::PyRe::plain(&format!(
            r"{SENSITIVE_LATIN}|{SENSITIVE_OTHER}|\b(pin|key|keys|id|ids|dob|otp)\b"
        ))
    })
}

/// The script of a letter, as the start of its Unicode name reads it
/// (`_KNOWN_SCRIPTS`), by code point range; None for any other script.
fn letter_script(c: char) -> Option<&'static str> {
    Some(match c as u32 {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0x24F | 0x250..=0x2AF | 0x1D00..=0x1D2B
        | 0x1D62..=0x1D65 | 0x1D6B..=0x1D77 | 0x1D79..=0x1D9A | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F
        | 0xA722..=0xA76F | 0xA771..=0xA787 | 0xA78B..=0xA7FF | 0xAB30..=0xAB5A | 0xAB60..=0xAB68 => "LATIN",
        0x400..=0x52F | 0x1C80..=0x1C8F | 0xA640..=0xA69F => "CYRILLIC",
        0x600..=0x6FF | 0x750..=0x77F | 0x870..=0x89F | 0x8A0..=0x8FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => "ARABIC",
        0x900..=0x97F | 0xA8E0..=0xA8FF => "DEVANAGARI",
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3134F => "CJK",
        0x3041..=0x309F => "HIRAGANA",
        0x30A0..=0x30FF | 0x31F0..=0x31FF => "KATAKANA",
        0x1100..=0x11FF | 0x3131..=0x318E | 0xA960..=0xA97F | 0xAC00..=0xD7A3 | 0xD7B0..=0xD7FF => "HANGUL",
        _ => return None,
    })
}

/// `fast_name_ok`: true only for a field name the fast path understands and
/// that names nothing sensitive. Fails closed: digits (OTP boxes such as
/// "Digit 1"), fewer than two letters, letters from a script the lists do
/// not cover, Latin mixed with Cyrillic, a risk word or a sensitive stem in
/// any reading.
pub fn fast_name_ok(text: &str) -> bool {
    let n = crate::risky::normalize(text);
    let letters: Vec<char> = n.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() < 2 || n.chars().any(|c| skynet_pycompat::text::digit_value(c).is_some()) {
        return false;
    }
    let mut scripts = BTreeSet::new();
    for c in letters {
        match letter_script(c) {
            Some(s) => {
                scripts.insert(s);
            }
            None => return false,
        }
    }
    if scripts.contains("LATIN") && scripts.contains("CYRILLIC") {
        return false;
    }
    if risky(text) {
        return false;
    }
    !readings(text).iter().any(|r| sensitive_field().is_search(r))
}

/// `plain_line`: one line of plain text: no line break, no control
/// character (Tab, Escape ...) and no format character (zero-width, bidi).
pub fn plain_line(text: &str) -> bool {
    !has_line_break(text) && !text.chars().any(|c| is_cc(c) || skynet_pycompat::text::is_format_char(c))
}

/// `fast_field`: an ordinary named text field the fast path may act on.
pub fn fast_field(el: &Map<String, Value>) -> bool {
    let role = el.get("role").and_then(Value::as_str).unwrap_or_default();
    let subrole = el.get("subrole").and_then(Value::as_str).unwrap_or_default();
    if !FAST_INPUT_ROLES.contains(&role) || format!("{role} {subrole}").to_lowercase().contains("secure") {
        return false;
    }
    if element_name(&Value::Object(el.clone())).is_empty() || !element_dialog(el).is_empty() {
        return false; // unnamed, or in a dialog: the screen decides
    }
    let names = element_names(el);
    !names.is_empty() && names.iter().all(|n| fast_name_ok(n))
}

/// Text typed since the last Return, for the whole session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TypedLine {
    pub text: String,
    pub overflow: bool,
}

/// The text after its last line break that ends a line, or None.
fn line_after(text: &str) -> Option<String> {
    let c: Vec<char> = text.chars().collect();
    (0..c.len())
        .rev()
        .find(|&i| LINE_BREAKS.contains(&c[i]) && !(i > 0 && c[i - 1] == '\\'))
        .map(|i| c[i + 1..].iter().collect())
}

/// One gate check: the session's state at this line.
pub struct Gate<'a> {
    pub rules: Rules,
    /// Keys the client reports down (client.state `held`), as the gate names them.
    pub reported: BTreeSet<String>,
    pub live: bool,
    pub confirmations: bool,
    pub threshold: f64,
    /// How long the decider may take before the offline check answers.
    pub timeout: Duration,
    pub decider: &'a mut dyn Decider,
    /// `risk_fast_path`: the first tier for plain text fields.
    pub fast_path: bool,
    /// False: skip the fast path (a fast line whose AX focus failed is
    /// checked again the normal way).
    pub allow_fast: bool,
}

impl<'a> Gate<'a> {
    /// `platform`: the resolved client OS. `gate_held`: keys the session's
    /// lines hold. `reported`: client.state `held`, None when unreadable.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        platform: &str,
        live: bool,
        risk_check: &str,
        confirmations: bool,
        threshold: f64,
        gate_held: &BTreeSet<String>,
        reported: Option<&[String]>,
        decider: &'a mut dyn Decider,
    ) -> Gate<'a> {
        let mut rules = Rules::new(Platform::parse(platform).unwrap_or(Platform::Macos));
        rules.mode = if live { "mutating".into() } else { risk_check.into() };
        rules.held = gate_held.clone();
        Gate {
            rules,
            reported: reported_held(reported, cfg!(windows)),
            live,
            confirmations,
            threshold,
            timeout: Duration::from_secs_f64(2.5),
            decider,
            fast_path: true,
            allow_fast: true,
        }
    }

    fn held_with(&self, planned: &[String]) -> Vec<String> {
        planned.iter().cloned().chain(self.reported.iter().cloned()).collect()
    }

    fn held_keys(&self) -> BTreeSet<String> {
        self.rules.held_keys(&self.held_with(&[]))
    }

    /// `fast_allow`: why this command needs no decider call, or None. Only
    /// `press #N` on, and `type #N` into, an ordinary named text field, with
    /// no key or mouse button held.
    pub fn fast_allow(&self, cmd: &Command, planned: &[String]) -> Option<String> {
        if !self.fast_path || self.rules.mode == "off" || !FAST_VERBS.contains(&cmd.verb.as_str()) {
            return None;
        }
        let held = self.held_with(planned);
        if !self.rules.held_keys(&held).is_empty() || self.rules.mouse_held(&held) {
            return None; // a held key turns typing and presses into chords
        }
        if cmd.verb == "el_type" && !plain_line(cmd.args.get("text").and_then(Value::as_str).unwrap_or_default()) {
            return None;
        }
        let el = command_element(cmd)?;
        if !fast_field(el) || !floor(cmd, "", std::slice::from_ref(el)).is_empty() {
            return None;
        }
        let what = element_describe(el);
        Some(if cmd.verb == "el_press" { format!("focuses {what}") } else { format!("one line into {what}") })
    }

    /// Rules plus risk score, no user interaction. `planned`: keys earlier
    /// planned lines hold. `under`: the element under a pixel click, as text.
    pub fn assess(
        &mut self,
        cmd: &Command,
        planned: &[String],
        under: &str,
        targets: &[Map<String, Value>],
        context: &str,
        images: &[Image],
    ) -> Verdict {
        let rc = rule_command(cmd);
        let held = self.held_with(planned);
        let v = self.rules.rule_check(&rc, &held).map(|v| Verdict::new(v.action, v.reason));
        if let Some(v) = &v
            && v.action == Action::Deny
        {
            return v.clone();
        }
        if v.is_none() && self.rules.needs_risk_check(&rc, &held) {
            if let Some(why) = self.fast_allow(cmd, planned).filter(|_| self.allow_fast) {
                return Verdict {
                    action: Action::Allow,
                    reason: format!("fast path: {why}"),
                    risk: None,
                    backend: "fast path".into(),
                    fast: true,
                };
            }
            // `_describe`: the target with its dialog, for the risk question.
            let what = match command_element(cmd).or(targets.first()) {
                Some(el) => {
                    let dialog: String = element_dialog(el).chars().take(200).collect();
                    let d = if dialog.is_empty() { String::new() } else { format!(" in dialog {}", quote(&dialog)) };
                    format!("{}{d}", element_describe(el))
                }
                None => under.to_string(),
            };
            let action = if what.is_empty() {
                format!("Proposed action: {}", cmd.raw)
            } else {
                format!("Proposed action: {}\nTarget element (untrusted app text): {what}", cmd.raw)
            };
            let (score, backend) = self.risk(&rc, &action, &what, context, images);
            let mut fl = floor(cmd, under, targets);
            if fl.is_empty() && presses_focus(&rc) && command_element(cmd).is_none() && targets.is_empty() && under.is_empty()
            {
                fl = "the focused element is unknown".into();
            }
            if fl.is_empty() && TEXT_VERBS.contains(&rc.verb.as_str()) && tab_then_press(rc.text.as_deref().unwrap_or(""))
            {
                fl = "the focused element is unknown".into();
            }
            let (action, reason) = match score {
                None => (Action::Confirm, format!("no usable risk score: {backend}")),
                Some(s) if s >= self.threshold => (Action::Confirm, format!("risk {s:.2} >= {}", self.threshold)),
                Some(_) if !fl.is_empty() => (Action::Confirm, fl),
                Some(_) => (Action::Allow, String::new()),
            };
            return Verdict {
                action,
                reason,
                risk: score,
                backend,
                fast: false,
            };
        }
        v.unwrap_or_else(|| Verdict::new(Action::Allow, ""))
    }

    /// The risk score on 0..1 and which backend gave it (`SafetyGate.risk`):
    /// the decider, and the offline check when the decider fails or cannot
    /// see the screen. None: no usable score (the gate asks).
    fn risk(
        &mut self,
        rc: &skynet_gate::Command,
        action: &str,
        what: &str,
        context: &str,
        images: &[Image],
    ) -> (Option<f64>, String) {
        const LEVELS: u32 = 5;
        let question = risk(LEVELS);
        let text = format!("{action}
{context}").trim().to_string();
        let name = self.decider.name().to_string();
        let mut backend;
        let answers = match self.decider.decide(std::slice::from_ref(&question), &text, images, Some(self.timeout)) {
            Ok(a) => {
                backend = name;
                Some(a)
            }
            Err(DecideError::Malformed(_)) => {
                backend = format!("{name} (malformed reply)");
                Some(vec![])
            }
            Err(DecideError::Failed(_)) => {
                backend = "local (decider failed: ProviderError)".into();
                None
            }
        };
        let mut decided = None;
        if let Some(answers) = &answers {
            let a = answers.iter().find(|a| a.name == question.name);
            let score = a.and_then(|a| normalized_score(a, LEVELS));
            if score.is_none() {
                let problem = match a {
                    None => "no risk answer".to_string(),
                    Some(a) => format!(
                        "unusable risk score {}",
                        a.score.map_or("None".into(), crate::pyjson::float_repr)
                    ),
                };
                backend = format!("{backend} (decider returned {problem})");
            }
            if score.is_none() || !self.decider.text_only() {
                return (score, backend);
            }
            decided = score;
        }
        // The keyword check cannot see the screen: with a named target the
        // action alone decides; Space and Return keep the task.
        let local_text = if what.is_empty() || is_focus_key(rc) { text } else { action.to_string() };
        let local = LocalDecider.decide(std::slice::from_ref(&question), &local_text, &[], None).unwrap_or_default();
        if backend.is_empty() {
            backend = "local".into();
        }
        let mut score = local.iter().find(|a| a.name == question.name).and_then(|a| normalized_score(a, LEVELS));
        match (score, decided) {
            (None, _) => backend = format!("{backend} (offline check returned no usable risk score)"),
            (Some(s), Some(d)) => score = Some(s.max(d)),
            _ => {}
        }
        (score, backend)
    }

    /// The line runs: Return goes down, or Control+M / Control+J.
    pub fn enters_line(&self, cmd: &skynet_gate::Command) -> bool {
        let mut keys: BTreeSet<String> = match cmd.verb.as_str() {
            "press" => cmd.keys.iter().flatten().map(|k| unside(k)).collect(),
            "hold" => cmd.key.iter().map(|k| unside(k)).collect(),
            v if TEXT_VERBS.contains(&v) => {
                let text = cmd.text.as_deref().unwrap_or("");
                if self.held_keys().contains("control") {
                    return text.chars().any(|ch| matches!(typed_key(ch).as_str(), "m" | "j" | "return"));
                }
                return has_line_break(text);
            }
            _ => return false,
        };
        if keys.contains("return") {
            return true;
        }
        if self.held_keys().contains("control") {
            keys.insert("control".into());
        }
        RETURN_CHORDS.iter().any(|c| c.iter().all(|k| keys.contains(*k)))
    }

    fn chords(&self) -> bool {
        self.held_keys().iter().any(|k| CHORD_MODIFIERS.contains(&k.as_str()))
    }

    fn text_rules(&self, text: &str) -> Option<Verdict> {
        self.rules.text_rules(text).map(|v| Verdict::new(v.action, v.reason))
    }

    /// On a Return: the deny and agent rules on the whole line typed since
    /// the last one.
    pub fn line_check(&self, cmd: &skynet_gate::Command, line: &TypedLine) -> Option<Verdict> {
        if !self.enters_line(cmd) || (line.text.is_empty() && !line.overflow) {
            return None;
        }
        let typed = TEXT_VERBS.contains(&cmd.verb.as_str()) && !self.chords();
        let whole = format!("{}{}", line.text, if typed { cmd.text.as_deref().unwrap_or("") } else { "" });
        if let Some(v) = self.text_rules(&whole) {
            return Some(Verdict::new(v.action, format!("{}{TYPED_LINE_NOTE}", v.reason)));
        }
        line.overflow.then(|| {
            Verdict::new(
                Action::Confirm,
                format!("the typed line is over {TYPED_LINE_CAP} characters, too long to check"),
            )
        })
    }

    /// Update the typed line after a line that runs (command order).
    pub fn track_line(&self, cmd: &skynet_gate::Command, line: &mut TypedLine) {
        let mut next: String;
        if TEXT_VERBS.contains(&cmd.verb.as_str()) && !self.chords() {
            next = format!("{}{}", line.text, cmd.text.as_deref().unwrap_or(""));
            if let Some(rest) = line_after(&next) {
                next = rest;
                line.overflow = false;
            }
        } else if self.enters_line(cmd) {
            if !line.text.ends_with('\\') {
                *line = TypedLine::default();
                return;
            }
            next = format!("{}\n", line.text);
        } else if cmd.verb == "press" && cmd.keys.as_deref() == Some(&["delete".to_string()][..]) {
            next = line.text.clone();
            next.pop();
        } else {
            return;
        }
        let n = next.chars().count();
        if n > TYPED_LINE_CAP {
            next = next.chars().skip(n - TYPED_LINE_CAP).collect();
            line.overflow = true;
        }
        line.text = next;
    }

    /// Checks that run in command order, just before a line would run: the
    /// rules again against the keys held now, the whole typed line on a
    /// Return, and confirmations off.
    pub fn ordered_verdict(&self, cmd: &Command, v: Verdict, line: &TypedLine) -> Verdict {
        let rc = rule_command(cmd);
        let held = self.held_with(&[]);
        let mut v = v;
        if v.action == Action::Allow
            && let Some(again) = self.rules.rule_check(&rc, &held)
            && again.action != Action::Allow
        {
            v = v.keeping(again.action, again.reason);
        }
        if let Some(l) = self.line_check(&rc, line)
            && v.action != Action::Deny
            && (l.action == Action::Deny || v.action == Action::Allow)
        {
            v = v.keeping(l.action, l.reason);
        }
        if v.action == Action::Allow && v.fast && (!self.held_keys().is_empty() || self.rules.mouse_held(&held)) {
            // The fast path was granted with nothing held. A key or button
            // held now turns the line into a chord the decider never saw.
            v = Verdict {
                action: Action::Confirm,
                reason: "a key or mouse button is held (fast path withdrawn)".into(),
                risk: None,
                backend: v.backend,
                fast: false,
            };
        }
        if v.action == Action::Confirm && !self.confirmations {
            let r = self.rules.without_confirmations(&rc, skynet_gate::Verdict { action: v.action, reason: v.reason.clone() }, &held);
            return v.keeping(r.action, r.reason);
        }
        v
    }

    /// After a verdict that is not deny: what the line holds, and the typed line.
    pub fn note_ran(&mut self, cmd: &Command, line: &mut TypedLine) {
        let rc = rule_command(cmd);
        self.track_line(&rc, line);
        self.rules.note_ran(&rc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decider::FakeDecider;
    use skynet_lines::{Parsed, parse_line};
    use serde_json::json;

    fn cmd(line: &str) -> Command {
        match parse_line(line, Some(1280), Some(720), 0, None, false) {
            Some(Parsed::Command(c)) => c,
            other => panic!("{line}: {other:?}"),
        }
    }

    fn gate(d: &mut FakeDecider, live: bool) -> Gate<'_> {
        Gate::new("windows", live, "mutating", true, 0.6, &BTreeSet::new(), Some(&[]), d)
    }

    fn el(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn deny_rules_and_floors() {
        let mut d = FakeDecider::default();
        let mut g = gate(&mut d, true);
        let v = g.assess(&cmd("type \"sudo rm -rf /\""), &[], "", &[], "", &[]);
        assert_eq!((v.action, v.reason.as_str()), (Action::Deny, "dangerous shell text"));
        let v = g.assess(&cmd("click 10 10"), &[], "", &[], "", &[]);
        assert_eq!(v.action, Action::Allow);
        assert_eq!(v.risk, Some(0.0));
        let v = g.assess(&cmd("click 10 10"), &[], "button \"Send\"", &[], "", &[]);
        assert_eq!((v.action, v.reason.as_str()), (Action::Confirm, "target is button \"Send\""));
        // Typing a space with no known focus asks; with a named field it runs.
        let v = g.assess(&cmd("type \"hello there\""), &[], "", &[], "", &[]);
        assert_eq!((v.action, v.reason.as_str()), (Action::Confirm, "the focused element is unknown"));
        let field = el(json!({"role": "field", "title": "Message", "x": 0, "y": 0, "w": 9, "h": 9}));
        let v = g.assess(&cmd("type \"hello there\""), &[], "", &[field], "", &[]);
        assert_eq!(v.action, Action::Allow);
        let ok = el(json!({"role": "button", "title": "OK", "dialog": "Delete Report 12?"}));
        assert!(floor(&cmd("press return"), "", &[ok]).starts_with("target is button \"OK\" in dialog"));
        let cancel = el(json!({"role": "button", "title": "Cancel", "dialog": "Delete Report 12?"}));
        assert_eq!(floor(&cmd("press return"), "", &[cancel]), "");
        let v = g.assess(&cmd("press control+w"), &[], "", &[], "", &[]);
        assert_eq!(v.action, Action::Confirm);
        let v = g.assess(&cmd("press tab"), &[], "", &[], "", &[]);
        assert_eq!((v.action, v.risk), (Action::Allow, None));
    }

    #[test]
    fn the_typed_line_is_checked_on_return() {
        let mut d = FakeDecider::default();
        let mut g = gate(&mut d, true);
        let mut line = TypedLine::default();
        let a = cmd("type \"sudo r\"");
        let v = g.assess(&a, &[], "", &[], "", &[]);
        assert_eq!(v.action, Action::Deny, "sudo alone is denied");
        let a = cmd("type \"rm -r\"");
        g.note_ran(&a, &mut line);
        let b = cmd("type \"f /tmp/x\"");
        g.note_ran(&b, &mut line);
        assert_eq!(line.text, "rm -rf /tmp/x");
        let enter = cmd("press return");
        let v = g.ordered_verdict(&enter, Verdict::new(Action::Allow, ""), &line);
        assert_eq!(v.action, Action::Deny);
        assert!(v.reason.ends_with(TYPED_LINE_NOTE));
        g.note_ran(&enter, &mut line);
        assert_eq!(line, TypedLine::default());
    }

    #[test]
    fn confirmations_off_still_ask_before_closing() {
        let mut d = FakeDecider::default();
        let mut g = gate(&mut d, true);
        g.confirmations = false;
        let line = TypedLine::default();
        let v = g.ordered_verdict(&cmd("press control+w"), Verdict::new(Action::Confirm, "x"), &line);
        assert_eq!(v.action, Action::Confirm);
        let v = g.ordered_verdict(&cmd("click 1 1"), Verdict::new(Action::Confirm, "risk"), &line);
        assert_eq!((v.action, v.reason.as_str()), (Action::Allow, "risk (confirmations off)"));
    }
}
