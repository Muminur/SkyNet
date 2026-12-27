//! Instant commands: a small English (and some Spanish) grammar matched
//! before any model call. Port of `src/skynet/instant.py`; a match becomes
//! ordinary command lines that go through the safety gate and the session's
//! mode exactly like lines a model wrote.

use std::sync::OnceLock;

use skynet_lines::commands::{MAX_OPEN_CHARS as MAX_LINK_CHARS, MAX_TYPE_CHARS, quote};
use skynet_lines::keys::{is_modifier, normalize_key, parse_combo};
use skynet_lines::links::link_error;
use skynet_pycompat::text::{is_printable, len, lower, strip};
use regex::Regex;

pub const REPEAT_WINDOW_S: f64 = 15.0;
pub const NOTCH_PX: i64 = 120;
pub const DEFAULT_NOTCHES: i64 = 3;
pub const MAX_NOTCHES: i64 = 30;
pub const MAX_OPEN_CHARS: usize = 60;
pub const PAGE_FRACTION: f64 = 0.85;
pub const MAX_PAGES: i64 = 10;

const SHORTCUT_PHRASES: &[(&str, &str)] = &[
    (
        "find",
        r"find|find\s+(?:on|in)\s+(?:this\s+|the\s+)?page|(?:open|show)\s+(?:the\s+)?find(?:\s+bar)?|search\s+(?:on\s+)?(?:this|the)\s+page|abr[ea]\s+(?:la\s+)?barra\s+de\s+b[uú]squeda|buscar\s+en\s+(?:la|esta)\s+p[aá]gina",
    ),
    (
        "back",
        r"(?:go\s+)?back|go\s+back\s+a\s+page|(?:ir\s+)?atr[aá]s|vuelve\s+atr[aá]s|volver(?:\s+atr[aá]s)?|regresar",
    ),
    ("forward", r"go\s+forward|(?:ir\s+)?adelante|avanzar"),
    (
        "reload",
        r"(?:reload|refresh)(?:\s+(?:the|this)\s+page)?|(?:recarga|recargar|actualiza|actualizar)(?:\s+(?:la|esta)\s+p[aá]gina)?",
    ),
    (
        "new_tab",
        r"(?:open\s+)?(?:a\s+)?new\s+tab|(?:abr[ea]\s+)?(?:una\s+)?nueva\s+pesta[nñ]a",
    ),
    ("undo", r"undo(?:\s+(?:that|it|this))?|deshac(?:er|e)(?:\s+eso)?"),
];
const BROWSER_ONLY: &[&str] = &["find", "back", "forward", "reload", "new_tab"];
const BROWSER_NAMES: &[&str] = &[
    "chrome", "msedge", "edge", "arc", "orion", "zen", "zen browser", "duckduckgo", "librewolf", "waterfox",
    "floorp", "vivaldi", "sigmaos", "dia", "comet", "thorium", "yandex", "whale", "naver whale", "epiphany",
    "gnome web", "konqueror",
];

struct Res {
    tasky: Regex,
    article: Regex,
    open_name: Regex,
    polite: Regex,
    please_suffix: Regex,
    open: Regex,
    verb: Regex,
    scroll: Regex,
    page_scroll: Regex,
    page_key: Regex,
    another_page: Regex,
    tab: Regex,
    zoom: Regex,
    click: Regex,
    shortcut: Regex,
    repeat: Regex,
    browser_family: Regex,
    exe: Regex,
    domain: Regex,
    host_split: Regex,
    leading_the_my: Regex,
    app_suffix: Regex,
    folder_suffix: Regex,
    the_prefix: Regex,
    key_suffix: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| {
        let re = |p: &str| Regex::new(p).expect("instant pattern compiles");
        let shortcut = SHORTCUT_PHRASES
            .iter()
            .map(|(name, rx)| format!("(?P<{name}>{rx})"))
            .collect::<Vec<_>>()
            .join("|");
        Res {
            tasky: re(
                r"(?i)\b(and|then|in|into|on|onto|to|with|for|from|at|about|after|before|until|so|that|which|if)\b|[,;:!?]",
            ),
            article: re(r"(?i)^(a|an|the|my|some|this|that|new)\b"),
            open_name: re(r"^[\w .'&+~/-]+$"),
            polite: re(r"(?i)^(?:please\s+|hey\s+skynet[,\s]+|skynet[,\s]+|can you\s+|could you\s+)+"),
            please_suffix: re(r"(?i)\splease[.!]*$"),
            open: re(r"(?i)^open\s+(.+)$"),
            verb: re(r"(?s)^(\S+)(?:\s+(.*))?$"),
            scroll: re(
                r"(?i)^scroll\s+(up|down)(?:\s+(?:by\s+)?(\d{1,3})(?:\s+(?:times|notches|steps|lines))?|\s+(a\s+(?:little\s+)?bit|a\s+little|a\s+lot|more))?$",
            ),
            page_scroll: re(
                r"(?i)^(?:scroll|go|move)\s+(up|down)\s+(?:by\s+)?(?:(half)\s+(?:a\s+|of\s+a\s+)?|(a|one|two|three|four|five|\d{1,2})\s+(?:full\s+|whole\s+|entire\s+)?)(?:page|screen)s?$",
            ),
            page_key: re(r"(?i)^page\s+(up|down)$"),
            another_page: re(
                r"(?i)^(?:another|one\s+more|next)\s+(?:full\s+)?(?:page|screen)$|^another(?:\s+one)?$",
            ),
            tab: re(r"(?i)^(?:(?:go|switch)\s+to\s+)?(?:the\s+)?(next|previous|prev)\s+tab$"),
            zoom: re(r"(?i)^zoom\s+(in|out)$"),
            click: re(r"(?i)^(?:(double|right)[\s-]+)?click(?:\s+(?:here|there|it|that))?$"),
            shortcut: re(&format!("(?i)^(?:{shortcut})$")),
            repeat: re(
                r"(?i)^(?:(again|once\s+more|one\s+more\s+time|keep\s+going|keep\s+scrolling|scroll\s+more|more)|((?:a\s+)?(?:little|tiny|bit|wee)(?:\s+bit)?\s+more))$",
            ),
            browser_family: re(
                r"^(?:google\s+chrome|chromium|microsoft\s+edge|mozilla\s+firefox|firefox|safari|brave(?:\s+browser)?|opera)(?:\s.*)?$",
            ),
            exe: re(r"\.exe$"),
            domain: re(r"(?i-u)^(?:(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63})$"),
            host_split: re(r"[/#?]"),
            leading_the_my: re(r"(?i)^(the|my)\s+"),
            app_suffix: re(r"(?i)\s(app|application)$"),
            folder_suffix: re(r"(?i)\sfolder$"),
            the_prefix: re(r"(?i)^(the\s+)"),
            key_suffix: re(r"(?i)\s(key|keys)$"),
        }
    })
}

/// True when `app` (a reported or target app name) is a known web browser.
pub fn is_browser(app: Option<&str>) -> bool {
    let Some(app) = app else { return false };
    let r = res();
    let lowered = lower(strip(app));
    let name = r.exe.replace(&lowered, "");
    let name = strip(&name);
    BROWSER_NAMES.contains(&name) || r.browser_family.is_match(name)
}

fn shortcut_keys(name: &str, platform: &str) -> Vec<String> {
    let mac = platform == "macos";
    let keys: [&str; 2] = match name {
        "back" if mac => ["cmd", "["],
        "back" => ["alt", "left"],
        "forward" if mac => ["cmd", "]"],
        "forward" => ["alt", "right"],
        other => {
            let key = match other {
                "find" => "f",
                "reload" => "r",
                "new_tab" => "t",
                _ => "z",
            };
            [if mac { "cmd" } else { "control" }, key]
        }
    };
    keys.iter().map(|k| k.to_string()).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    Open(String),
    /// dy in pixels, or signed pages (down > 0) when `pages` is not 0.
    Scroll { dy: i64, pages: f64 },
    Press(Vec<String>),
    Click { count: u8, right: bool },
    Type(String),
    Repeat { dx: i64, dy: i64, scale: f64 },
}

impl Intent {
    pub fn kind(&self) -> &'static str {
        match self {
            Intent::Open(_) => "open",
            Intent::Scroll { .. } => "scroll",
            Intent::Press(_) => "press",
            Intent::Click { .. } => "click",
            Intent::Type(_) => "type",
            Intent::Repeat { .. } => "repeat",
        }
    }

    /// Whether running this presses a key chord that holds a modifier (the
    /// grammar writes `alt` and `control` as well as the canonical names).
    pub fn uses_modifier(&self) -> bool {
        match self {
            Intent::Press(keys) => keys.iter().any(|k| normalize_key(k, false).is_some_and(|k| is_modifier(&k))),
            _ => false,
        }
    }
}

/// Whether `intent` must be planned by the model rather than run at once.
/// The Windows Background executor only posts window messages, which cannot
/// carry a modifier: it refuses every chord that holds one, so an instant
/// command that presses one ("undo", "go back", "next tab") would only fail.
/// The model can reach the same end through the app's menus and buttons.
pub fn needs_planner(intent: &Intent, mode: &str, platform: &str) -> bool {
    mode == "background" && platform == "windows" && intent.uses_modifier()
}

/// A matched command that cannot run here; the message is for the user.
#[derive(Debug, Clone, PartialEq)]
pub struct InstantError(pub String);

fn quoted(s: &str) -> Option<String> {
    let s = strip(s);
    let c: Vec<char> = s.chars().collect();
    if c.len() >= 2 && c[0] == c[c.len() - 1] && "\"'“".contains(c[0]) {
        return Some(c[1..c.len() - 1].iter().collect());
    }
    if c.len() >= 2 && c[0] == '“' && c[c.len() - 1] == '”' {
        return Some(c[1..c.len() - 1].iter().collect());
    }
    None
}

/// `open_links.instant_link`: a web address for a bare domain, an explicit
/// scheme as written (even when invalid, so the planner never retries it),
/// else None.
pub fn instant_link(name: &str) -> Option<String> {
    let r = res();
    let host = r.host_split.split(name).next().unwrap_or_default();
    let (domain, port) = host.split_once(':').unwrap_or((host, ""));
    let d = domain.to_ascii_lowercase();
    let mut local = ["com.", "org.", "net.", "io."].iter().any(|p| d.starts_with(p)) && d.matches('.').count() >= 2;
    local |= [".app", ".exe", ".txt", ".md", ".pdf", ".docx", ".xlsx"]
        .iter()
        .any(|s| d.ends_with(s));
    if !local && r.domain.is_match(domain) && (port.is_empty() || port.chars().all(|c| c.is_ascii_digit())) {
        return Some(format!("https://{name}"));
    }
    let b = name.as_bytes();
    let scheme = b.first().is_some_and(u8::is_ascii_alphabetic) && {
        let i = 1 + b[1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
            .count();
        b.get(i) == Some(&b':')
    };
    scheme.then(|| name.to_string())
}

/// The instant command `text` asks for, or None (send it to the model).
/// `last_scroll`: (time, dx, dy) of the last scroll that ran. `platform`:
/// the resolved client OS. `app`: the app input goes to, if known.
pub fn match_text(
    text: &str,
    last_scroll: Option<(f64, i64, i64)>,
    now: f64,
    platform: &str,
    app: Option<&str>,
) -> Option<Intent> {
    let r = res();
    if strip(text).contains('\n') || len(text) > MAX_TYPE_CHARS + 16 {
        return None;
    }
    let mut request = r.polite.replace(strip(text), "").into_owned();
    if let Some(m) = r.please_suffix.find(&request) {
        let head = skynet_pycompat::text::rstrip(&request[..m.start()]);
        request = head.strip_suffix(',').unwrap_or(head).to_string();
    }
    if let Some(m) = r.open.captures(&request) {
        let rest = &m[1];
        let q = quoted(rest);
        if (q.is_some() || !rest.chars().any(skynet_pycompat::text::is_space))
            && let Some(link) = instant_link(q.as_deref().unwrap_or(rest))
        {
            return Some(Intent::Open(link));
        }
    }
    let replaced = request.replace('’', "'");
    let s = strip(replaced.trim_end_matches([' ', '.', '!']));
    if s.is_empty() {
        return None;
    }
    let low = lower(s);
    let vm = r.verb.captures(s)?;
    let verb = lower(&vm[1]);
    let rest = strip(vm.get(2).map_or("", |m| m.as_str())).to_string();

    // Quoted words are text to act on, never a shortcut ("search 'undo'").
    if !s.chars().any(|c| "\"'“”‘«»".contains(c)) {
        let probe = strip(low.trim_start_matches(['¡', '¿']));
        if let Some(c) = r.shortcut.captures(probe) {
            let name = SHORTCUT_PHRASES.iter().map(|(n, _)| *n).find(|n| c.name(n).is_some())?;
            if BROWSER_ONLY.contains(&name) && !is_browser(app) {
                return None;
            }
            return Some(Intent::Press(shortcut_keys(name, platform)));
        }
    }

    if verb == "type" && !rest.is_empty() {
        let body = match quoted(&rest) {
            Some(q) => q,
            None => {
                if r.article.is_match(&rest) || r.tasky.is_match(&rest) {
                    return None;
                }
                rest.clone()
            }
        };
        if body.is_empty() || len(&body) > MAX_TYPE_CHARS || body.contains('\n') || !is_printable(&body) {
            return None;
        }
        return Some(Intent::Type(body));
    }

    if verb == "open" && !rest.is_empty() {
        let name = r.leading_the_my.replace(&rest, "");
        let name = r.app_suffix.replace(strip(&name), "").into_owned();
        let name = r.folder_suffix.replace(strip(&name), "").into_owned();
        let name = strip(&name).to_string();
        let banned = ["tab", "window", "it", "this", "that", "up", "a new tab", "new tab"];
        if name.is_empty()
            || len(&name) > MAX_OPEN_CHARS
            || skynet_pycompat::text::split(&name).len() > 4
            || !r.open_name.is_match(&name)
            || r.article.is_match(&name)
            || r.tasky.is_match(&name)
            || banned.contains(&lower(&name).as_str())
        {
            return None;
        }
        return Some(Intent::Open(name));
    }

    if let Some(m) = r.scroll.captures(&low) {
        let sign = if &m[1] == "down" { 1 } else { -1 };
        let mut notches = DEFAULT_NOTCHES;
        if let Some(n) = m.get(2) {
            notches = n.as_str().parse().ok()?;
            if !(1..=MAX_NOTCHES).contains(&notches) {
                return None;
            }
        } else if let Some(w) = m.get(3) {
            let w = w.as_str();
            notches = if w.contains("lot") {
                8
            } else if w == "more" {
                DEFAULT_NOTCHES
            } else {
                1
            };
        }
        return Some(Intent::Scroll {
            dy: sign * notches * NOTCH_PX,
            pages: 0.0,
        });
    }

    if let Some(m) = r.page_scroll.captures(&low) {
        let sign = if &m[1] == "down" { 1.0 } else { -1.0 };
        if m.get(2).is_some() {
            return Some(Intent::Scroll { dy: 0, pages: sign * 0.5 });
        }
        let word = &m[3];
        let n: i64 = match word {
            "a" | "one" | "1" => 1,
            "two" => 2,
            "three" => 3,
            "four" => 4,
            "five" => 5,
            d => d.parse().ok()?,
        };
        if !(1..=MAX_PAGES).contains(&n) {
            return None;
        }
        return Some(Intent::Scroll {
            dy: 0,
            pages: sign * n as f64,
        });
    }

    if let Some(m) = r.page_key.captures(&low) {
        let pages = if &m[1] == "down" { 1.0 } else { -1.0 };
        return Some(Intent::Scroll { dy: 0, pages });
    }

    if r.another_page.is_match(&low) {
        if let Some((t, dx, dy)) = last_scroll
            && (0.0..=REPEAT_WINDOW_S).contains(&(now - t))
            && (dx != 0 || dy != 0)
        {
            return Some(Intent::Repeat { dx, dy, scale: 1.0 });
        }
        if low.starts_with("another") && !low.contains("page") && !low.contains("screen") {
            return None;
        }
        return Some(Intent::Scroll { dy: 0, pages: 1.0 });
    }

    if let Some(m) = r.tab.captures(&low) {
        let keys: &[&str] = if &m[1] == "next" {
            &["control", "tab"]
        } else {
            &["control", "shift", "tab"]
        };
        return Some(Intent::Press(keys.iter().map(|k| k.to_string()).collect()));
    }

    if let Some(m) = r.zoom.captures(&low) {
        let shortcut = if platform == "macos" { "cmd" } else { "control" };
        let key = if &m[1] == "in" { "=" } else { "-" };
        return Some(Intent::Press(vec![shortcut.into(), key.into()]));
    }

    if verb == "press" && !rest.is_empty() {
        let chord = r.the_prefix.replace(&rest, "");
        let chord = r.key_suffix.replace(&chord, "");
        let chord = strip(&chord).replace('+', " ");
        let words = skynet_pycompat::text::split(&chord);
        if words.is_empty() || words.len() > 5 {
            return None;
        }
        let keys = parse_combo(&words.join("+"), cfg!(windows))?;
        return Some(Intent::Press(keys));
    }

    if let Some(m) = r.click.captures(&low) {
        return Some(match m.get(1).map(|g| g.as_str()) {
            Some("double") => Intent::Click { count: 2, right: false },
            Some("right") => Intent::Click { count: 1, right: true },
            _ => Intent::Click { count: 1, right: false },
        });
    }

    if let Some(m) = r.repeat.captures(&low)
        && let Some((t, dx, dy)) = last_scroll
        && (0.0..=REPEAT_WINDOW_S).contains(&(now - t))
        && (dx != 0 || dy != 0)
    {
        let scale = if m.get(2).is_some() { 0.5 } else { 1.0 };
        return Some(Intent::Repeat { dx, dy, scale });
    }
    None
}

/// Python's round(): half to even.
fn py_round(x: f64) -> i64 {
    skynet_pycompat::text::round(x)
}

fn scaled(v: i64, k: f64) -> i64 {
    if v == 0 {
        return 0;
    }
    let m = 40.max(py_round(v.abs() as f64 * k));
    if v < 0 { -m } else { m }
}

/// A point in global desktop coordinates as pixels of `frame`, or None when
/// it is outside it (`instant.pointer_in_frame`). A cropped frame (Private
/// mode) carries its `region` in the same coordinates; a whole display maps
/// through its origin and size from `session.create`.
pub fn pointer_in_frame(
    gx: f64,
    gy: f64,
    frame: &crate::frames::Frame,
    displays: &std::collections::BTreeMap<u32, serde_json::Value>,
) -> Option<(i64, i64)> {
    if !gx.is_finite() || !gy.is_finite() {
        return None;
    }
    let [ox, oy, w, h] = match frame.region {
        Some(r) => r,
        None => {
            let d = displays.get(&frame.display)?;
            let of = |v: &serde_json::Value| v.as_f64();
            [of(&d["origin"][0])?, of(&d["origin"][1])?, of(&d["width_pt"])?, of(&d["height_pt"])?]
        }
    };
    let (lx, ly) = (gx - ox, gy - oy);
    if !(w > 0.0 && h > 0.0 && 0.0 <= lx && lx < w && 0.0 <= ly && ly < h) {
        return None;
    }
    Some(((lx * f64::from(frame.width) / w) as i64, (ly * f64::from(frame.height) / h) as i64))
}

/// Command lines for `intent` on a frame of `width` x `height` pixels.
/// `pointer`: the user's pointer in that frame's pixels, if known.
pub fn plan(intent: &Intent, width: i64, height: i64, pointer: Option<(i64, i64)>) -> Result<Vec<String>, InstantError> {
    if width <= 0 || height <= 0 {
        return Err(InstantError("no screen frame yet".into()));
    }
    let pointer = pointer.filter(|(x, y)| (0..width).contains(x) && (0..height).contains(y));
    let (x, y) = pointer.unwrap_or((width / 2, height / 2));
    Ok(match intent {
        Intent::Scroll { dy, pages } => {
            let mut dy = *dy;
            if *pages != 0.0 {
                let m = NOTCH_PX.max(py_round(pages.abs() * height as f64 * PAGE_FRACTION));
                dy = if *pages < 0.0 { -m } else { m };
            }
            vec![format!("scroll {x} {y} 0 {dy}")]
        }
        Intent::Repeat { dx, dy, scale } => {
            vec![format!("scroll {x} {y} {} {}", scaled(*dx, *scale), scaled(*dy, *scale))]
        }
        Intent::Press(keys) => vec![format!("press {}", keys.join("+"))],
        Intent::Type(text) => vec![format!("type {}", quote(text))],
        Intent::Open(name) => {
            if let Some(e) = link_error(name) {
                return Err(InstantError(e.into()));
            }
            if len(name) > MAX_LINK_CHARS {
                return Err(InstantError(format!("open address exceeds {MAX_LINK_CHARS} characters")));
            }
            vec![format!("open {}", quote(name))]
        }
        Intent::Click { count, right } => {
            if pointer.is_none() {
                return Err(InstantError(
                    "Point at what to click, then hold the talk keys and say “click”: \
                     the pointer is not over the screen SkyNet sees."
                        .into(),
                ));
            }
            if *count == 2 {
                vec![format!("double {x} {y}")]
            } else {
                vec![format!("click {x} {y}{}", if *right { " right" } else { "" })]
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(text: &str) -> Option<Intent> {
        match_text(text, None, 0.0, "windows", None)
    }

    fn keys(k: &[&str]) -> Option<Intent> {
        Some(Intent::Press(k.iter().map(|s| s.to_string()).collect()))
    }

    /// The cases of Python's `test_pointer_maps_through_region_or_display`,
    /// and a scaled display left of the main one.
    #[test]
    fn a_pointer_maps_through_the_region_or_the_display() {
        use serde_json::json;
        let mut f = crate::frames::tests::frame(1, 0.0, b"", true);
        (f.width, f.height, f.region) = (128, 96, Some([100.0, 50.0, 64.0, 48.0]));
        let none = Default::default();
        assert_eq!(pointer_in_frame(110.0, 60.0, &f, &none), Some((20, 20)));
        assert_eq!(pointer_in_frame(99.0, 60.0, &f, &none), None);
        assert_eq!(pointer_in_frame(164.0, 60.0, &f, &none), None, "the right edge is outside");
        assert_eq!(pointer_in_frame(f64::NAN, 60.0, &f, &none), None);
        f.region = None;
        assert_eq!(pointer_in_frame(110.0, 60.0, &f, &none), None, "an unknown display");
        // 125 %, two monitors, the captured one left of and above the main one.
        let displays = [(1, json!({"id": 1, "width_pt": 1920, "height_pt": 1080, "scale": 1.25, "origin": [-1920, -200]}))].into();
        (f.width, f.height) = (1280, 720);
        assert_eq!(pointer_in_frame(-1920.0, -200.0, &f, &displays), Some((0, 0)));
        assert_eq!(pointer_in_frame(-960.0, 340.0, &f, &displays), Some((640, 360)));
        assert_eq!(pointer_in_frame(-1.0, 879.0, &f, &displays), Some((1279, 719)));
        assert_eq!(pointer_in_frame(0.0, 340.0, &f, &displays), None, "the main display is not captured");
        let flat = [(1, json!({"id": 1, "width_pt": 0, "height_pt": 1080, "origin": [0, 0]}))].into();
        assert_eq!(pointer_in_frame(0.0, 0.0, &f, &flat), None);
    }

    #[test]
    fn matches_the_grammar() {
        assert_eq!(m("scroll down"), Some(Intent::Scroll { dy: 360, pages: 0.0 }));
        assert_eq!(m("please scroll up 2"), Some(Intent::Scroll { dy: -240, pages: 0.0 }));
        assert_eq!(m("scroll down a lot"), Some(Intent::Scroll { dy: 960, pages: 0.0 }));
        assert_eq!(m("scroll down 31"), None);
        assert_eq!(m("page down"), Some(Intent::Scroll { dy: 0, pages: 1.0 }));
        assert_eq!(m("scroll up half a page"), Some(Intent::Scroll { dy: 0, pages: -0.5 }));
        assert_eq!(m("next tab"), keys(&["control", "tab"]));
        assert_eq!(m("zoom in"), keys(&["control", "="]));
        assert_eq!(match_text("zoom in", None, 0.0, "macos", None), keys(&["cmd", "="]));
        assert_eq!(m("undo"), keys(&["control", "z"]));
        assert_eq!(m("reload"), None, "browser only");
        assert_eq!(match_text("reload", None, 0.0, "windows", Some("Google Chrome")), keys(&["control", "r"]));
        assert_eq!(match_text("go back", None, 0.0, "windows", Some("msedge.exe")), keys(&["alt", "left"]));
        assert_eq!(m("click"), Some(Intent::Click { count: 1, right: false }));
        assert_eq!(m("double click here"), Some(Intent::Click { count: 2, right: false }));
        assert_eq!(m("type \"hi there\""), Some(Intent::Type("hi there".into())));
        assert_eq!(m("type a reply to Anna"), None);
        assert_eq!(m("open Notes"), Some(Intent::Open("Notes".into())));
        assert_eq!(m("open the settings and turn on dark mode"), None);
        assert_eq!(m("open example.com"), Some(Intent::Open("https://example.com".into())));
        assert_eq!(m("show me a dry run"), None);
        assert_eq!(m("again"), None, "no scroll before");
        assert_eq!(
            match_text("a little more", Some((1.0, 0, 360)), 5.0, "windows", None),
            Some(Intent::Repeat { dx: 0, dy: 360, scale: 0.5 })
        );
        assert_eq!(match_text("again", Some((1.0, 0, 360)), 30.0, "windows", None), None);
    }

    #[test]
    fn chords_with_a_modifier_are_told_apart_from_plain_keys() {
        // Every instant command that sends a chord, as the grammar plans it on Windows.
        for text in ["undo", "next tab", "previous tab", "zoom in", "zoom out", "press ctrl+s", "press alt", "press win", "press shift+tab"] {
            let i = m(text).unwrap_or_else(|| panic!("{text}"));
            assert!(i.uses_modifier(), "{text}: {i:?}");
        }
        for (platform, app) in [("windows", "Google Chrome"), ("macos", "Safari")] {
            for text in ["find", "go back", "go forward", "reload", "new tab"] {
                let i = match_text(text, None, 0.0, platform, Some(app)).unwrap_or_else(|| panic!("{text}"));
                assert!(i.uses_modifier(), "{platform} {text}: {i:?}");
            }
        }
        // alt+left is written with `alt` here, not the grammar's `option`.
        assert_eq!(match_text("go back", None, 0.0, "windows", Some("msedge")), keys(&["alt", "left"]));
        for text in ["press enter", "press return", "press tab", "press escape", "press backspace", "press down", "press space"] {
            let i = m(text).unwrap_or_else(|| panic!("{text}"));
            assert!(!i.uses_modifier(), "{text}: {i:?}");
        }
        for i in [
            Intent::Scroll { dy: 120, pages: 0.0 },
            Intent::Repeat { dx: 0, dy: 120, scale: 1.0 },
            Intent::Click { count: 1, right: false },
            Intent::Type("ctrl+s".into()),
            Intent::Open("Notes".into()),
        ] {
            assert!(!i.uses_modifier(), "{i:?}");
        }
    }

    /// The line it writes names the key that was asked for, whichever word was
    /// said: `press delete` once stood for Backspace.
    #[test]
    fn delete_and_backspace_are_written_as_the_key_they_mean() {
        for (text, line) in [
            ("press backspace", "press backspace"),
            ("press delete", "press forwarddelete"),
            ("press the del key", "press forwarddelete"),
            ("press ctrl backspace", "press control+backspace"),
            ("press page down", ""),
            ("press pagedown", "press pagedown"),
        ] {
            let lines = m(text).map(|i| plan(&i, 100, 100, None).unwrap().concat()).unwrap_or_default();
            assert_eq!(lines, line, "{text}");
        }
    }

    #[test]
    fn background_on_windows_leaves_modifier_chords_to_the_planner() {
        let undo = m("undo").unwrap();
        assert!(needs_planner(&undo, "background", "windows"));
        // Nowhere else: the other modes and platforms can press the chord.
        for (mode, platform) in [("drive", "windows"), ("dry-run", "windows"), ("guide", "windows"), ("background", "macos"), ("background", "linux")] {
            assert!(!needs_planner(&undo, mode, platform), "{mode} {platform}");
        }
        // Plain keys, scrolling, typing and opening stay instant in Background.
        for text in ["press enter", "scroll down", "page down", "type \"hi\"", "open Notes"] {
            let i = m(text).unwrap_or_else(|| panic!("{text}"));
            assert!(!needs_planner(&i, "background", "windows"), "{text}");
        }
    }

    #[test]
    fn plans_lines() {
        let i = Intent::Scroll { dy: 0, pages: 1.0 };
        assert_eq!(plan(&i, 1280, 720, None).unwrap(), ["scroll 640 360 0 612"]);
        assert_eq!(
            plan(&Intent::Click { count: 1, right: true }, 100, 100, Some((5, 6))).unwrap(),
            ["click 5 6 right"]
        );
        assert!(plan(&Intent::Click { count: 1, right: false }, 100, 100, None).is_err());
        assert!(plan(&Intent::Open("javascript:alert(1)".into()), 10, 10, None).is_err());
        assert_eq!(
            plan(&Intent::Repeat { dx: 0, dy: 60, scale: 0.5 }, 10, 10, None).unwrap(),
            ["scroll 5 5 0 40"]
        );
    }
}
