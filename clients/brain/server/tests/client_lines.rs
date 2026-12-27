//! Every line the brain accepts means the same to the client that gets it.
//!
//! The brain sends most lines as the model wrote them and the client's core
//! (`skynet_client_core`) reads them again, so the two grammars and key tables
//! must agree. The lines are the Python parser's recorded cases
//! (`clients/brain/lines/tests/fixtures/lines_cases.json`), which the brain's
//! own parser is checked against.

use skynet_client_core::draw::{self, DrawLine, PointAt};
use skynet_client_core::lines::{Button, Line, key_name, parse};
use skynet_lines::commands::{Command, Elements, Parsed, parse_line};
use serde_json::Value;

fn button(b: Button) -> &'static str {
    match b {
        Button::Left => "left",
        Button::Right => "right",
        Button::Middle => "middle",
    }
}

/// None: the client reads the line as the brain did, else what differs.
fn differs(c: &Command) -> Option<String> {
    let n = |k: &str| c.int(k);
    let text = |k: &str| c.args.get(k).and_then(Value::as_str).unwrap_or_default();
    if skynet_lines::draw::is_any_draw_verb(&c.verb) {
        let got = match draw::parse(&c.raw, &|_| Some([10.0, 20.0, 30.0, 40.0])) {
            Some(Ok(d)) => d,
            other => return Some(format!("{other:?}")),
        };
        let DrawLine::Draw(d) = got else { return None };
        let want = c.args.get("text").or(c.args.get("label")).and_then(Value::as_str).filter(|t| !t.is_empty());
        let same = d.text.as_deref() == want
            && d.id.as_deref() == c.args.get("id").and_then(Value::as_str)
            && d.keep == c.args.contains_key("keep")
            && c.args.get("width").is_none_or(|w| w.as_f64() == Some(d.width));
        return (!same).then(|| format!("{d:?}"));
    }
    if c.verb == "point_at" || c.verb == "el_point" {
        let (at, label) = match draw::parse_point(&c.raw) {
            Some(Ok(p)) => p,
            other => return Some(format!("{other:?}")),
        };
        let same = match at {
            // The client keeps the fraction the brain rounds.
            PointAt::Xy(x, y) => (x - n("x") as f64).abs() <= 0.5 && (y - n("y") as f64).abs() <= 0.5,
            PointAt::Element(e) => e as i64 == n("el"),
        };
        // The brain squeezes the spaces of a label before it checks it.
        let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let same = same && (c.verb == "el_point" || squash(&label.clone().unwrap_or_default()) == text("label"));
        return (!same).then(|| format!("{at:?} {label:?}"));
    }
    let got = match parse(&c.raw) {
        Ok(l) => l,
        Err(e) => return Some(e),
    };
    let key = || match text("key") {
        "mouse" => format!("mouse_{}", text("button")),
        k => k.to_string(),
    };
    let same = match &got {
        Line::Move { x, y } => c.verb == "move" && (*x, *y) == (n("x"), n("y")),
        Line::Double { x, y } => c.verb == "double" && (*x, *y) == (n("x"), n("y")),
        Line::Click { x, y, button: b, count } => {
            c.verb == "click" && (*x, *y, *count as i64) == (n("x"), n("y"), n("count")) && button(*b) == text("button")
        }
        Line::Drag { x1, y1, x2, y2 } => {
            c.verb == "drag" && [*x1, *y1, *x2, *y2] == [n("x1"), n("y1"), n("x2"), n("y2")]
        }
        Line::Scroll { x, y, dx, dy } => c.verb == "scroll" && [*x, *y, *dx, *dy] == [n("x"), n("y"), n("dx"), n("dy")],
        Line::Type { text: t } => c.verb == "type" && t == text("text"),
        Line::Press { keys } => {
            c.verb == "press" && c.args["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_string()).eq(keys.iter().map(|k| key_name(k)))
        }
        Line::Hold { key: k } => c.verb == "hold" && key_name(k) == key(),
        Line::Release { key: k } => c.verb == "release" && key_name(k) == key(),
        Line::Wait { ms } => c.verb == "wait" && *ms as i64 == n("ms"),
        Line::PressElement { n: e } => c.verb == "el_press" && *e as i64 == n("el"),
        Line::FocusElement { n: e } => c.verb == "el_focus" && *e as i64 == n("el"),
        Line::TypeElement { n: e, text: t } => c.verb == "el_type" && *e as i64 == n("el") && t == text("text"),
        Line::Copy { x, y, w, h } => c.verb == "copy" && [*x, *y, *w, *h] == [n("x"), n("y"), n("w"), n("h")],
        Line::Open { target } => c.verb == "open" && target == text("text"),
        Line::NoInput { verb } => *verb == c.verb,
    };
    (!same).then(|| format!("{got:?}"))
}

/// Characters only Python counts as spaces (U+001C to U+001F) and digits of
/// other scripts: a known difference. The client refuses such a number or key,
/// and keeps such a space in typed text. The recorded cases have them to
/// compare the brain's two parsers.
fn only_the_brain_reads(line: &str) -> bool {
    line.chars().any(|c| ('\u{1c}'..='\u{1f}').contains(&c) || (c.is_numeric() && !c.is_ascii_digit()))
}

#[test]
fn every_line_the_brain_accepts_means_the_same_to_the_client() {
    let f: Value = serde_json::from_str(include_str!("../../lines/tests/fixtures/lines_cases.json")).unwrap();
    let (mut checked, mut wrong) = (0, vec![]);
    for case in f["lines"].as_array().unwrap() {
        let elements = case["e"].as_u64().map(|i| {
            let t = &f["tables"][i as usize];
            let items = t["items"].as_object().unwrap().iter().map(|(k, v)| (k.parse().unwrap(), v.clone())).collect();
            Elements { table: t["table"].clone(), items }
        });
        let (line, w, h) = (case["l"].as_str().unwrap(), case["w"].as_i64(), case["h"].as_i64());
        let windows = case["k"].as_bool().unwrap();
        if only_the_brain_reads(line) {
            continue;
        }
        if let Some(Parsed::Command(c)) = parse_line(line, w, h, 0, elements.as_ref(), windows) {
            checked += 1;
            if let Some(got) = differs(&c) {
                wrong.push(format!("{:?}: brain {} {:?}, client {got}", c.raw, c.verb, c.args));
            }
        }
    }
    wrong.dedup();
    assert!(checked > 8_000, "{checked}");
    assert!(wrong.is_empty(), "{} lines differ:\n{}", wrong.len(), wrong[..wrong.len().min(40)].join("\n"));
}

/// Drawing lines are rewritten before they are sent, so the client never sees
/// the spellings only the brain reads (commas, single quotes, `rect`, `colour`).
#[test]
fn a_drawing_line_is_sent_in_the_one_form_the_client_reads() {
    for (line, sent) in [
        ("rect 10,20,30,40 'Here' colour=RED", "box 10 20 30 40 \"Here\" color=red"),
        ("ink oval 10, 20, 30, 40", "ellipse 10 20 30 40"),
        ("badge 2, 50, 60, 'Type \"x\"' id=a keep", "step 2 50 60 \"Type \\\"x\\\"\" @a keep"),
        ("callout 5,5 'a\\tb'", "card 5 5 \"a\\tb\""),
        ("answer Yes, it is", "answer \"Yes, it is\""),
    ] {
        let Some(Parsed::Command(c)) = parse_line(line, Some(1280), Some(720), 0, None, false) else { panic!("{line}") };
        assert_eq!(c.raw, sent);
        assert_eq!(differs(&c), None, "{line}");
    }
}
