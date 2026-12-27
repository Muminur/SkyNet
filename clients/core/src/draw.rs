//! Drawing on the user's screen (`x-draw` in protocol/skynet-protocol.v1.json):
//! shapes, ink and the written answer card, sent as ordinary command lines.
//! They never post input. This module parses them and keeps the scene with
//! the client's limits: at most 24 drawings (the oldest one not kept fades
//! first), 8 kept, a drawing fades after about 6 s unless kept. Coordinates
//! stay in frame pixels here; the overlay maps them to the screen.

use std::collections::VecDeque;

pub const MAX_ON_SCREEN: usize = 24;
pub const MAX_KEPT: usize = 8;
pub const FADE_S: f64 = 6.0;
pub const MAX_LABEL: usize = 120;
pub const MAX_CARD: usize = 600;
pub const MAX_ANSWER: usize = 4000;

/// Every verb a drawing line starts with.
pub const VERBS: &[&str] = &[
    "box", "highlight", "circle", "ellipse", "line", "arrow", "stroke", "step", "label", "card", "text", "pen",
    "marker", "erase", "clear", "answer",
];

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Box { x: f64, y: f64, w: f64, h: f64 },
    Circle { x: f64, y: f64, r: f64 },
    Ellipse { x: f64, y: f64, w: f64, h: f64 },
    Line { x1: f64, y1: f64, x2: f64, y2: f64 },
    Arrow { x1: f64, y1: f64, x2: f64, y2: f64, straight: bool },
    Stroke { points: Vec<(f64, f64)> },
    Step { k: u8, x: f64, y: f64 },
    Label { x: f64, y: f64 },
    Card { x: f64, y: f64 },
    Text { x: f64, y: f64 },
    /// Ink from (x, y) through relative moves; `marker` is a highlighter.
    Pen { x: f64, y: f64, moves: Vec<(f64, f64)>, marker: bool },
    /// The written answer card; with no point, a place the overlay picks.
    Answer { at: Option<(f64, f64)> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Drawing {
    pub id: Option<String>,
    pub shape: Shape,
    pub text: Option<String>,
    /// RGBA.
    pub color: [u8; 4],
    pub keep: bool,
    /// Line width in points (1-24).
    pub width: f64,
    /// Ink pace in points per second.
    pub speed: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DrawLine {
    Draw(Drawing),
    EraseId(String),
    EraseRect { x: f64, y: f64, w: f64, h: f64 },
    Clear,
}

/// The canopy orange, the default ink.
pub const DEFAULT_COLOR: [u8; 4] = [255, 98, 51, 255];

fn named(name: &str) -> Option<[u8; 4]> {
    Some(match name {
        "red" => [255, 59, 48, 255],
        "orange" => [255, 98, 51, 255],
        "yellow" => [255, 204, 0, 255],
        "green" => [52, 199, 89, 255],
        "mint" => [0, 199, 190, 255],
        "teal" => [48, 176, 199, 255],
        "cyan" => [50, 173, 230, 255],
        "blue" => [0, 122, 255, 255],
        "indigo" => [88, 86, 214, 255],
        "purple" => [175, 82, 222, 255],
        "pink" => [255, 45, 85, 255],
        "brown" => [162, 132, 94, 255],
        "gray" | "grey" => [142, 142, 147, 255],
        "white" => [255, 255, 255, 255],
        "black" => [0, 0, 0, 255],
        _ => return None,
    })
}

fn hex_color(s: &str) -> Option<[u8; 4]> {
    let h = s.strip_prefix('#')?;
    if !(h.len() == 6 || h.len() == 8) || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let b = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([b(0)?, b(2)?, b(4)?, if h.len() == 8 { b(6)? } else { 255 }])
}

/// Words and quoted strings, separated by spaces or commas, as the brain reads
/// them: `"` or `'`, with `\\ \" \' \n \t` escapes (any other stays as it is).
/// The brain rewrites a drawing line before it sends it, but sends `point X Y`
/// as the model wrote it.
fn tokens(rest: &str) -> Result<Vec<Tok>, String> {
    let mut out = vec![];
    let mut it = rest.chars().peekable();
    while let Some(&c) = it.peek() {
        if c.is_whitespace() || c == ',' {
            it.next();
        } else if c == '"' || c == '\'' {
            it.next();
            let mut s = String::new();
            loop {
                match it.next() {
                    None => return Err("unclosed quote".into()),
                    Some('\\') => match it.next() {
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        Some(x @ ('"' | '\'' | '\\')) => s.push(x),
                        Some(x) => s.extend(['\\', x]),
                        None => return Err("unclosed quote".into()),
                    },
                    Some(x) if x == c => break,
                    Some(x) => s.push(x),
                }
            }
            out.push(Tok::Quoted(s));
        } else {
            let mut s = String::new();
            while let Some(&x) = it.peek() {
                if x.is_whitespace() || matches!(x, ',' | '"' | '\'') {
                    break;
                }
                s.push(x);
                it.next();
            }
            out.push(Tok::Word(s));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Quoted(String),
}

/// An element's frame-pixel rect, for `#N` forms.
pub type ElementRect<'a> = &'a dyn Fn(u32) -> Option<[f64; 4]>;

/// The verb of a drawing line, if the line is one.
pub fn verb_of(line: &str) -> Option<&'static str> {
    let first = line.split_whitespace().next()?.to_ascii_lowercase();
    VERBS.iter().copied().find(|v| *v == first)
}

/// Where `point` shows: a frame pixel, or an element of the table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointAt {
    Xy(f64, f64),
    Element(u32),
}

/// `point X Y ["label"]` or `point #N ["label"]` (also written `point_at`
/// and `el_point`). None: not such a line (`point "what"` is the brain's
/// own pointer lane, nothing to show).
pub fn parse_point(line: &str) -> Option<Result<(PointAt, Option<String>), String>> {
    let line = line.trim();
    let verb = line.split_whitespace().next()?.to_ascii_lowercase();
    if !matches!(verb.as_str(), "point" | "point_at" | "el_point") {
        return None;
    }
    let toks = match tokens(line[verb.len()..].trim()) {
        Ok(t) => t,
        Err(e) => return Some(Err(e)),
    };
    let word = |i: usize| match toks.get(i) {
        Some(Tok::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    // `point 10 20: "Send"`: the colon is no part of the place.
    let number = |w: &str| w.trim_end_matches(':').parse::<f64>();
    let (at, mut used) = match (word(0), word(1)) {
        (Some(w), _) if w.starts_with('#') => match w[1..].trim_end_matches(':').parse::<u32>() {
            Ok(n) if n > 0 => (PointAt::Element(n), 1),
            _ => return Some(Err(format!("bad element {w}"))),
        },
        (Some(x), Some(y)) => match (x.parse::<f64>(), number(y)) {
            (Ok(x), Ok(y)) if x.is_finite() && y.is_finite() => (PointAt::Xy(x, y), 2),
            _ => return Some(Err("point needs X Y or #N".into())),
        },
        _ => return None,
    };
    if word(used) == Some(":") {
        used += 1;
    }
    let label = match &toks[used..] {
        [] => None,
        [Tok::Quoted(t)] if t.chars().count() <= MAX_LABEL => Some(t.clone()),
        [Tok::Quoted(_)] => return Some(Err(format!("a label is at most {MAX_LABEL} characters"))),
        _ => return Some(Err("point X Y \"label\" or point #N \"label\"".into())),
    };
    Some(Ok((at, label)))
}

/// Parse a drawing line. None: not a drawing line at all.
pub fn parse(line: &str, element: ElementRect<'_>) -> Option<Result<DrawLine, String>> {
    let verb = verb_of(line)?;
    let rest = line.trim_start()[verb.len()..].trim();
    Some(parse_rest(verb, rest, element))
}

fn parse_rest(verb: &str, rest: &str, element: ElementRect<'_>) -> Result<DrawLine, String> {
    let toks = tokens(rest)?;
    let mut nums: Vec<f64> = vec![];
    let mut text: Option<String> = None;
    let mut id: Option<String> = None;
    let mut el: Option<[f64; 4]> = None;
    let (mut color, mut keep, mut width, mut speed, mut straight) = (DEFAULT_COLOR, false, 3.0, 600.0, false);
    for t in toks {
        match t {
            Tok::Quoted(s) => {
                if text.replace(s).is_some() {
                    return Err("one text per line".into());
                }
            }
            Tok::Word(w) => {
                if let Some(n) = w.strip_prefix('#').and_then(|n| n.parse::<u32>().ok()) {
                    el = Some(element(n).ok_or_else(|| format!("no element #{n}"))?);
                } else if let Some(i) = w.strip_prefix('@') {
                    if i.is_empty() || i.len() > 24 || !i.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                        return Err("an @id is 1-24 letters, digits, _ or -".into());
                    }
                    id = Some(i.to_string());
                } else if let Ok(v) = w.parse::<f64>() {
                    if !v.is_finite() {
                        return Err("not a number".into());
                    }
                    nums.push(v);
                } else if let Some((k, v)) = w.split_once('=') {
                    match k {
                        "color" => color = named(v).or_else(|| hex_color(v)).ok_or("unknown color")?,
                        "width" => width = v.parse::<f64>().ok().filter(|x| (1.0..=24.0).contains(x)).ok_or("width is 1-24")?,
                        "speed" => {
                            speed = match v {
                                "slow" => 250.0,
                                "normal" => 600.0,
                                "fast" => 1500.0,
                                n => n.parse::<f64>().ok().filter(|x| (50.0..=4000.0).contains(x)).ok_or("speed is 50-4000")?,
                            }
                        }
                        "icon" => {} // SF Symbols: the Mac shows them, Windows none
                        _ => return Err(format!("unknown option {k}")),
                    }
                } else if w == "keep" {
                    keep = true;
                } else if w == "straight" {
                    straight = true;
                } else if let Some(c) = named(&w) {
                    color = c;
                } else {
                    return Err(format!("unexpected {w}"));
                }
            }
        }
    }
    let n = |want: usize| -> Result<&[f64], String> {
        if nums.len() == want { Ok(&nums) } else { Err(format!("{verb} needs {want} numbers")) }
    };
    let center = |r: [f64; 4]| (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let text_limit = |max: usize| -> Result<(), String> {
        match &text {
            Some(t) if t.chars().count() > max => Err(format!("text over {max} characters")),
            _ => Ok(()),
        }
    };
    let shape = match verb {
        "clear" => return Ok(DrawLine::Clear),
        "erase" => {
            return match (&id, nums.len()) {
                (Some(i), 0) => Ok(DrawLine::EraseId(i.clone())),
                (None, 4) => Ok(DrawLine::EraseRect { x: nums[0], y: nums[1], w: nums[2], h: nums[3] }),
                _ => Err("erase @id or erase X Y W H".into()),
            };
        }
        "box" | "highlight" => match el {
            Some(r) => Shape::Box { x: r[0], y: r[1], w: r[2], h: r[3] },
            None => {
                let v = n(4)?;
                Shape::Box { x: v[0], y: v[1], w: v[2], h: v[3] }
            }
        },
        "ellipse" => match el {
            Some(r) => Shape::Ellipse { x: r[0], y: r[1], w: r[2], h: r[3] },
            None => {
                let v = n(4)?;
                Shape::Ellipse { x: v[0], y: v[1], w: v[2], h: v[3] }
            }
        },
        "circle" => match el {
            Some(r) => {
                let (x, y) = center(r);
                Shape::Circle { x, y, r: r[2].max(r[3]) / 2.0 + 6.0 }
            }
            None => {
                let v = n(3)?;
                Shape::Circle { x: v[0], y: v[1], r: v[2] }
            }
        },
        "line" => {
            let v = n(4)?;
            Shape::Line { x1: v[0], y1: v[1], x2: v[2], y2: v[3] }
        }
        "arrow" => match el {
            Some(r) => {
                // From up and to the left of the element, to its edge.
                let (x, y) = (r[0], r[1] + r[3] / 2.0);
                Shape::Arrow { x1: x - 80.0, y1: y - 60.0, x2: x - 4.0, y2: y, straight }
            }
            None => {
                let v = n(4)?;
                Shape::Arrow { x1: v[0], y1: v[1], x2: v[2], y2: v[3], straight }
            }
        },
        "stroke" => {
            if nums.len() % 2 == 1 || !(4..=96).contains(&nums.len()) {
                return Err("stroke needs 2-48 points".into());
            }
            Shape::Stroke { points: nums.chunks(2).map(|p| (p[0], p[1])).collect() }
        }
        "step" => {
            let k = *nums.first().ok_or("step needs a number")?;
            if !(1.0..=99.0).contains(&k) || k.fract() != 0.0 {
                return Err("step numbers are 1-99".into());
            }
            text_limit(MAX_LABEL)?;
            let (x, y) = match el {
                Some(r) => center(r),
                None if nums.len() == 3 => (nums[1], nums[2]),
                None => return Err("step K X Y or step K #N".into()),
            };
            Shape::Step { k: k as u8, x, y }
        }
        "label" | "card" | "text" => {
            let t = text.as_ref().ok_or_else(|| format!("{verb} needs \"text\""))?;
            if t.trim().is_empty() {
                return Err("empty text".into());
            }
            text_limit(if verb == "card" { MAX_CARD } else { MAX_LABEL })?;
            if verb != "card" && t.contains('\n') {
                return Err("one line of text".into());
            }
            let (x, y) = match el {
                Some(r) => (r[0], r[1] + r[3] + 6.0),
                None => {
                    let v = n(2)?;
                    (v[0], v[1])
                }
            };
            match verb {
                "label" => Shape::Label { x, y },
                "card" => Shape::Card { x, y },
                _ => Shape::Text { x, y },
            }
        }
        "pen" | "marker" => {
            if nums.len() < 4 || nums.len() % 2 == 1 || nums.len() > 2 + 128 {
                return Err(format!("{verb} X Y DX DY [...] with 1-64 moves"));
            }
            Shape::Pen { x: nums[0], y: nums[1], moves: nums[2..].chunks(2).map(|p| (p[0], p[1])).collect(), marker: verb == "marker" }
        }
        "answer" => {
            if text.as_ref().is_none_or(|t| t.trim().is_empty()) {
                return Err("answer needs \"text\"".into());
            }
            text_limit(MAX_ANSWER)?;
            let at = match (el, nums.len()) {
                (Some(r), _) => Some((r[0], r[1] + r[3] + 8.0)),
                (None, 2) => Some((nums[0], nums[1])),
                (None, 0) => None,
                _ => return Err("answer [X Y | #N] \"text\"".into()),
            };
            Shape::Answer { at }
        }
        _ => return Err(format!("unknown drawing {verb}")),
    };
    if verb == "label" || verb == "card" || verb == "text" || verb == "answer" || verb == "step" {
        // text checked above
    } else {
        text_limit(MAX_LABEL)?;
    }
    Ok(DrawLine::Draw(Drawing { id, shape, text, color, keep, width, speed }))
}

/// One drawing on screen and when it came.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub drawing: Drawing,
    pub born: f64,
}

impl Placed {
    /// 1 while fresh, then fading out over the last second.
    pub fn alpha(&self, now: f64) -> f64 {
        if self.drawing.keep {
            return 1.0;
        }
        ((FADE_S - (now - self.born)) / 1.0).clamp(0.0, 1.0)
    }
}

/// Everything drawn now, oldest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scene {
    pub items: VecDeque<Placed>,
}

impl Scene {
    /// Apply one line at time `now`. Err: refused (said back to the brain).
    pub fn apply(&mut self, line: DrawLine, now: f64) -> Result<(), String> {
        self.prune(now);
        match line {
            DrawLine::Clear => self.items.clear(),
            DrawLine::EraseId(id) => self.items.retain(|p| p.drawing.id.as_deref() != Some(id.as_str())),
            DrawLine::EraseRect { x, y, w, h } => self.items.retain(|p| {
                let (px, py) = anchor(&p.drawing.shape);
                !(px >= x && px <= x + w && py >= y && py <= y + h)
            }),
            DrawLine::Draw(d) => {
                if let Some(id) = &d.id {
                    // The same id replaces the drawing.
                    self.items.retain(|p| p.drawing.id.as_deref() != Some(id.as_str()));
                }
                if d.keep && self.items.iter().filter(|p| p.drawing.keep).count() >= MAX_KEPT {
                    return Err("draw_limit: 8 kept drawings already".into());
                }
                while self.items.len() >= MAX_ON_SCREEN {
                    match self.items.iter().position(|p| !p.drawing.keep) {
                        Some(i) => {
                            self.items.remove(i);
                        }
                        None => return Err("draw_limit".into()),
                    }
                }
                self.items.push_back(Placed { drawing: d, born: now });
            }
        }
        Ok(())
    }

    /// Drop what has faded.
    pub fn prune(&mut self, now: f64) {
        self.items.retain(|p| p.alpha(now) > 0.0);
    }

    /// Esc: everything goes. True when something was there.
    pub fn clear(&mut self) -> bool {
        let had = !self.items.is_empty();
        self.items.clear();
        had
    }
}

/// The point a drawing hangs on (for erase by area).
pub fn anchor(s: &Shape) -> (f64, f64) {
    match s {
        Shape::Box { x, y, w, h } | Shape::Ellipse { x, y, w, h } => (x + w / 2.0, y + h / 2.0),
        Shape::Circle { x, y, .. }
        | Shape::Step { x, y, .. }
        | Shape::Label { x, y }
        | Shape::Card { x, y }
        | Shape::Text { x, y }
        | Shape::Pen { x, y, .. } => (*x, *y),
        Shape::Line { x2, y2, .. } | Shape::Arrow { x2, y2, .. } => (*x2, *y2),
        Shape::Stroke { points } => points.first().copied().unwrap_or_default(),
        Shape::Answer { at } => at.unwrap_or_default(),
    }
}

/// A shape with every coordinate through `point` and lengths scaled by
/// `scale` (frame pixels to screen points).
pub fn map_shape(shape: &Shape, point: impl Fn(f64, f64) -> (f64, f64), scale: f64) -> Shape {
    let p = |x: f64, y: f64| point(x, y);
    match shape {
        Shape::Box { x, y, w, h } => {
            let (x, y) = p(*x, *y);
            Shape::Box { x, y, w: w * scale, h: h * scale }
        }
        Shape::Ellipse { x, y, w, h } => {
            let (x, y) = p(*x, *y);
            Shape::Ellipse { x, y, w: w * scale, h: h * scale }
        }
        Shape::Circle { x, y, r } => {
            let (x, y) = p(*x, *y);
            Shape::Circle { x, y, r: r * scale }
        }
        Shape::Line { x1, y1, x2, y2 } => {
            let ((x1, y1), (x2, y2)) = (p(*x1, *y1), p(*x2, *y2));
            Shape::Line { x1, y1, x2, y2 }
        }
        Shape::Arrow { x1, y1, x2, y2, straight } => {
            let ((x1, y1), (x2, y2)) = (p(*x1, *y1), p(*x2, *y2));
            Shape::Arrow { x1, y1, x2, y2, straight: *straight }
        }
        Shape::Stroke { points } => Shape::Stroke { points: points.iter().map(|(x, y)| p(*x, *y)).collect() },
        Shape::Step { k, x, y } => {
            let (x, y) = p(*x, *y);
            Shape::Step { k: *k, x, y }
        }
        Shape::Label { x, y } => {
            let (x, y) = p(*x, *y);
            Shape::Label { x, y }
        }
        Shape::Card { x, y } => {
            let (x, y) = p(*x, *y);
            Shape::Card { x, y }
        }
        Shape::Text { x, y } => {
            let (x, y) = p(*x, *y);
            Shape::Text { x, y }
        }
        Shape::Pen { x, y, moves, marker } => {
            let (x, y) = p(*x, *y);
            Shape::Pen { x, y, moves: moves.iter().map(|(dx, dy)| (dx * scale, dy * scale)).collect(), marker: *marker }
        }
        Shape::Answer { at } => Shape::Answer { at: at.map(|(x, y)| p(x, y)) },
    }
}

/// What draws on the screen: the drawings (in screen points, born on the
/// session clock `now`), the companion and where it should fly.
pub trait Overlay {
    fn update(&mut self, scene: &Scene, now: f64, companion: Companion, target: Option<(f64, f64)>);
}

/// The companion's states (`BuddyState` on the Mac), from the brain's label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Companion {
    #[default]
    Idle,
    Listening,
    Thinking,
    Working,
    Waiting,
    Paused,
    Error,
    Done,
}

impl Companion {
    pub fn from_label(label: &str) -> Companion {
        match label {
            "Listening" => Companion::Listening,
            "Thinking" => Companion::Thinking,
            "Working" => Companion::Working,
            "Paused" => Companion::Paused,
            "Waiting for you" => Companion::Waiting,
            "Error" => Companion::Error,
            "Done" => Companion::Done,
            _ => Companion::Idle,
        }
    }

    /// What the badge beside the pointer says. The brain's "Listening" only
    /// means it is ready for a request, with no microphone open: the badge
    /// says whose it is instead.
    pub fn word(self) -> &'static str {
        match self {
            Companion::Idle => "",
            Companion::Listening => "SkyNet",
            Companion::Thinking => "Thinking",
            Companion::Working => "Working",
            Companion::Waiting => "Waiting for you",
            Companion::Paused => "Paused",
            Companion::Error => "Error",
            Companion::Done => "Done",
        }
    }

    /// The color of the dot on the badge's logo, for a state worth a look.
    pub fn dot(self) -> Option<[u8; 4]> {
        matches!(self, Companion::Waiting | Companion::Paused | Companion::Error | Companion::Done).then(|| self.color())
    }

    /// RGBA (the Mac palette).
    pub fn color(self) -> [u8; 4] {
        match self {
            Companion::Idle | Companion::Listening | Companion::Thinking | Companion::Working => DEFAULT_COLOR,
            Companion::Waiting => [242, 166, 0, 255],
            Companion::Paused => [140, 145, 156, 255],
            Companion::Error => [227, 54, 90, 255],
            Companion::Done => [31, 169, 113, 255],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(line: &str) -> Result<DrawLine, String> {
        let el = |n: u32| (n == 3).then_some([100.0, 50.0, 40.0, 20.0]);
        parse(line, &el).expect("a drawing line")
    }

    fn drawing(line: &str) -> Drawing {
        match p(line).unwrap() {
            DrawLine::Draw(d) => d,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_line_of_the_spec() {
        assert_eq!(drawing("box 10 20 30 40 \"Here\"").shape, Shape::Box { x: 10.0, y: 20.0, w: 30.0, h: 40.0 });
        assert_eq!(drawing("highlight #3").shape, Shape::Box { x: 100.0, y: 50.0, w: 40.0, h: 20.0 });
        assert_eq!(drawing("circle 5 6 7").shape, Shape::Circle { x: 5.0, y: 6.0, r: 7.0 });
        assert!(matches!(drawing("circle #3").shape, Shape::Circle { x, y, .. } if x == 120.0 && y == 60.0));
        assert!(matches!(drawing("arrow 1 2 3 4 straight").shape, Shape::Arrow { straight: true, .. }));
        assert_eq!(drawing("stroke 0 0 10 10 20 0").shape, Shape::Stroke { points: vec![(0.0, 0.0), (10.0, 10.0), (20.0, 0.0)] });
        assert_eq!(drawing("step 2 #3 \"Type here\"").shape, Shape::Step { k: 2, x: 120.0, y: 60.0 });
        assert_eq!(drawing("label 5 5 \"This one\"").text.as_deref(), Some("This one"));
        assert_eq!(drawing("card 5 5 \"two\\nlines\"").text.as_deref(), Some("two\nlines"));
        assert_eq!(drawing(r#"answer "a\tb \\n""#).text.as_deref(), Some("a\tb \\n"), "a tab, and a backslash before an n");
        assert!(matches!(drawing("marker 1 1 5 0 5 0").shape, Shape::Pen { marker: true, ref moves, .. } if moves.len() == 2));
        assert_eq!(drawing("answer \"**Yes**\"").shape, Shape::Answer { at: None });
        assert_eq!(p("erase @tip").unwrap(), DrawLine::EraseId("tip".into()));
        assert_eq!(p("clear").unwrap(), DrawLine::Clear);
        let d = drawing("box @tip 1 2 3 4 color=#00FF0080 keep width=6 blue");
        assert_eq!((d.id.as_deref(), d.keep, d.width, d.color), (Some("tip"), true, 6.0, [0, 122, 255, 255]));
    }

    #[test]
    fn refusals() {
        assert!(parse("click 1 2", &|_| None).is_none(), "not a drawing");
        assert!(p("box 1 2 3").is_err());
        assert!(p("step 100 1 1").is_err());
        assert!(p("label 1 1 \"a\\nb\"").is_err());
        assert!(p("box #9").is_err());
        assert!(p("box 1 2 3 4 color=plaid").is_err());
        assert!(p(&format!("label 1 1 \"{}\"", "x".repeat(121))).is_err());
        assert!(p("erase").is_err());
        assert!(p("box 1 2 3 4 width=99").is_err());
    }

    #[test]
    fn the_scene_keeps_its_limits() {
        let mut s = Scene::default();
        let d = |id: &str, keep: bool| {
            DrawLine::Draw(Drawing {
                id: Some(id.into()),
                shape: Shape::Circle { x: 1.0, y: 1.0, r: 1.0 },
                text: None,
                color: DEFAULT_COLOR,
                keep,
                width: 3.0,
                speed: 600.0,
            })
        };
        for i in 0..MAX_KEPT {
            s.apply(d(&format!("k{i}"), true), 0.0).unwrap();
        }
        assert!(s.apply(d("k9", true), 0.0).is_err(), "eight kept at most");
        for i in 0..30 {
            s.apply(d(&format!("f{i}"), false), 0.0).unwrap();
        }
        assert_eq!(s.items.len(), MAX_ON_SCREEN, "the oldest unkept went first");
        assert_eq!(s.items.iter().filter(|p| p.drawing.keep).count(), MAX_KEPT);
        s.apply(d("f29", false), 1.0).unwrap();
        assert_eq!(s.items.iter().filter(|p| p.drawing.id.as_deref() == Some("f29")).count(), 1, "same id replaces");
        s.prune(10.0);
        assert_eq!(s.items.len(), MAX_KEPT, "unkept faded after 6 s");
        assert!(s.clear());
        assert!(!s.clear());
    }

    #[test]
    fn companion_from_labels() {
        assert_eq!(Companion::from_label("Waiting for you"), Companion::Waiting);
        assert_eq!(Companion::from_label("Listening").word(), "SkyNet", "no microphone is open");
        assert_eq!(Companion::from_label("Listening").dot(), None);
        assert_eq!(Companion::from_label("Error").dot(), Some(Companion::Error.color()));
        assert_eq!(Companion::from_label("whatever"), Companion::Idle);
    }

    #[test]
    fn point_lines() {
        let ok = |l: &str| parse_point(l).unwrap().unwrap();
        assert_eq!(ok("point 10 20"), (PointAt::Xy(10.0, 20.0), None));
        assert_eq!(ok("point 10, 20 \"Send\""), (PointAt::Xy(10.0, 20.0), Some("Send".into())));
        // As the brain accepts it, and sends it on unchanged.
        for line in ["point 10,20 'Send'", "point 10 20: \"Send\"", "point 10 20 : \"Send\"", "point 10 20\"Send\"", "Point 10 , 20 \"Send\""] {
            assert_eq!(ok(line), (PointAt::Xy(10.0, 20.0), Some("Send".into())), "{line}");
        }
        assert_eq!(ok(r#"point 1 2 "C:\dir \"x\"""#).1.as_deref(), Some(r#"C:\dir "x""#));
        assert_eq!(ok("point_at 1 2"), (PointAt::Xy(1.0, 2.0), None));
        assert_eq!(ok("el_point #4 \"Search\""), (PointAt::Element(4), Some("Search".into())));
        assert_eq!(ok("point #4"), (PointAt::Element(4), None));
        assert_eq!(parse_point("point \"the send button\""), None, "the brain's pointer lane");
        assert_eq!(parse_point("click 1 2"), None);
        assert!(parse_point("point #0").unwrap().is_err());
        assert!(parse_point("point 1 x").unwrap().is_err());
        assert!(parse_point("point 1 2 extra").unwrap().is_err());
        assert!(parse_point(&format!("point 1 2 \"{}\"", "x".repeat(MAX_LABEL + 1))).unwrap().is_err());
    }
}
