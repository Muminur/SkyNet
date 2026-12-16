//! JSON as Python's `json` module reads and writes it, where the brain puts
//! JSON text into a model prompt: keys in the order they arrived (a dict),
//! numbers as written (an int stays an int), and `json.dumps` formatting
//! (`", "` and `": "` separators, `ensure_ascii`, `repr` of floats).
//! serde_json sorts object keys, so prompt text built from it would differ.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum PyValue {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<PyValue>),
    /// Key order as in the source (a Python dict). A repeated key keeps its
    /// first place and its last value, as `json.loads` does.
    Dict(Vec<(String, PyValue)>),
}

impl PyValue {
    pub fn get(&self, key: &str) -> Option<&PyValue> {
        match self {
            PyValue::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// `d.update(other)`: existing keys keep their place.
    pub fn update(&mut self, other: &PyValue) {
        if let (PyValue::Dict(d), PyValue::Dict(o)) = (self, other) {
            for (k, v) in o {
                match d.iter_mut().find(|(kk, _)| kk == k) {
                    Some(slot) => slot.1 = v.clone(),
                    None => d.push((k.clone(), v.clone())),
                }
            }
        }
    }

    pub fn remove(&mut self, key: &str) {
        if let PyValue::Dict(d) = self {
            d.retain(|(k, _)| k != key);
        }
    }

    /// From serde_json (key order: serde_json's).
    pub fn from_json(v: &Value) -> PyValue {
        match v {
            Value::Null => PyValue::Null,
            Value::Bool(b) => PyValue::Bool(*b),
            Value::Number(n) if n.is_i64() || n.is_u64() => PyValue::Int(n.to_string()),
            Value::Number(n) => PyValue::Float(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => PyValue::Str(s.clone()),
            Value::Array(a) => PyValue::List(a.iter().map(PyValue::from_json).collect()),
            Value::Object(o) => PyValue::Dict(o.iter().map(|(k, v)| (k.clone(), PyValue::from_json(v))).collect()),
        }
    }
}

/// `json.loads`, keeping key order.
pub fn loads(text: &str) -> Result<PyValue, String> {
    let mut p = Parser { s: text.as_bytes(), i: 0, text };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err("extra data".into());
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    text: &'a str,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Result<(), String> {
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("expected {:?} at {}", c as char, self.i))
        }
    }

    fn value(&mut self, depth: usize) -> Result<PyValue, String> {
        if depth > 200 {
            return Err("too deep".into());
        }
        match self.s.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut out: Vec<(String, PyValue)> = vec![];
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(PyValue::Dict(out));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    self.eat(b':')?;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    match out.iter_mut().find(|(kk, _)| *kk == k) {
                        Some(slot) => slot.1 = v,
                        None => out.push((k, v)),
                    }
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(PyValue::Dict(out));
                        }
                        _ => return Err("bad object".into()),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut out = vec![];
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(PyValue::List(out));
                }
                loop {
                    self.ws();
                    out.push(self.value(depth + 1)?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(PyValue::List(out));
                        }
                        _ => return Err("bad array".into()),
                    }
                }
            }
            Some(b'"') => Ok(PyValue::Str(self.string()?)),
            Some(b't') if self.text[self.i..].starts_with("true") => {
                self.i += 4;
                Ok(PyValue::Bool(true))
            }
            Some(b'f') if self.text[self.i..].starts_with("false") => {
                self.i += 5;
                Ok(PyValue::Bool(false))
            }
            Some(b'n') if self.text[self.i..].starts_with("null") => {
                self.i += 4;
                Ok(PyValue::Null)
            }
            Some(c) if *c == b'-' || c.is_ascii_digit() => {
                let start = self.i;
                while self.i < self.s.len() && matches!(self.s[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.i += 1;
                }
                let n = &self.text[start..self.i];
                if n.contains(['.', 'e', 'E']) {
                    n.parse::<f64>().map(PyValue::Float).map_err(|e| e.to_string())
                } else {
                    n.parse::<i128>().map_err(|e| e.to_string())?;
                    Ok(PyValue::Int(n.trim_start_matches('+').to_string()))
                }
            }
            _ => Err(format!("unexpected input at {}", self.i)),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.eat(b'"')?;
        let mut out = String::new();
        loop {
            let rest = &self.text[self.i..];
            let mut chars = rest.char_indices();
            let Some((_, c)) = chars.next() else { return Err("unterminated string".into()) };
            match c {
                '"' => {
                    self.i += 1;
                    return Ok(out);
                }
                '\\' => {
                    let e = rest.as_bytes().get(1).copied().ok_or("bad escape")?;
                    self.i += 2;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = |p: &mut Parser| -> Result<u32, String> {
                                let h = p.text.get(p.i..p.i + 4).ok_or("bad \\u")?;
                                p.i += 4;
                                u32::from_str_radix(h, 16).map_err(|_| "bad \\u".to_string())
                            };
                            let mut cp = hex(self)?;
                            if (0xD800..0xDC00).contains(&cp) && self.text[self.i..].starts_with("\\u") {
                                let save = self.i;
                                self.i += 2;
                                let lo = hex(self)?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                } else {
                                    self.i = save;
                                }
                            }
                            // A lone surrogate cannot live in a Rust string.
                            out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err("bad escape".into()),
                    }
                }
                c if (c as u32) < 0x20 => return Err("control character in string".into()),
                c => {
                    out.push(c);
                    self.i += c.len_utf8();
                }
            }
        }
    }
}

/// Python's `repr(float)`.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    // Shortest round-trip digits and the decimal exponent.
    let e = format!("{:e}", x.abs());
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let sign = if x < 0.0 { "-" } else { "" };
    let n = digits.len() as i32;
    if (-4..16).contains(&exp) {
        let s = if exp >= n - 1 {
            format!("{digits}{}.0", "0".repeat((exp - n + 1) as usize))
        } else if exp >= 0 {
            let (a, b) = digits.split_at((exp + 1) as usize);
            format!("{a}.{b}")
        } else {
            format!("0.{}{digits}", "0".repeat((-exp - 1) as usize))
        };
        return format!("{sign}{s}");
    }
    let m = if n == 1 { digits } else { format!("{}.{}", &digits[..1], &digits[1..]) };
    format!("{sign}{m}e{}{:02}", if exp < 0 { "-" } else { "+" }, exp.abs())
}

fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn dump(v: &PyValue, out: &mut String) {
    match v {
        PyValue::Null => out.push_str("null"),
        PyValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        PyValue::Int(i) => out.push_str(i),
        PyValue::Float(f) => out.push_str(&float_repr(*f)),
        PyValue::Str(s) => dump_str(s, out),
        PyValue::List(l) => {
            out.push('[');
            for (i, x) in l.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump(x, out);
            }
            out.push(']');
        }
        PyValue::Dict(d) => {
            out.push('{');
            for (i, (k, x)) in d.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump_str(k, out);
                out.push_str(": ");
                dump(x, out);
            }
            out.push('}');
        }
    }
}

/// `json.dumps(v)` with the default settings.
pub fn dumps(v: &PyValue) -> String {
    let mut out = String::new();
    dump(v, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_like_python() {
        for (x, s) in [
            (1.0, "1.0"),
            (640.0, "640.0"),
            (0.1, "0.1"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (1e16, "1e+16"),
            (123456789012345.6, "123456789012345.6"),
            (-2.5, "-2.5"),
            (1.5e300, "1.5e+300"),
        ] {
            assert_eq!(float_repr(x), s);
        }
    }

    #[test]
    fn keeps_order_and_python_formatting() {
        let v = loads(r#"{"held": [], "frontmost_app": null, "pointer": {"x": 640.0, "y": 3}, "a": "é\n"}"#).unwrap();
        let want = format!(
            "{{\"held\": [], \"frontmost_app\": null, \"pointer\": {{\"x\": 640.0, \"y\": 3}}, \"a\": \"{}\"}}",
            "\\u00e9\\n"
        );
        assert_eq!(dumps(&v), want);
        let mut s = loads(r#"{"b": 1, "a": 2}"#).unwrap();
        s.update(&loads(r#"{"a": 3, "c": 4}"#).unwrap());
        assert_eq!(dumps(&s), r#"{"b": 1, "a": 3, "c": 4}"#);
        assert_eq!(dumps(&loads(r#""😀""#).unwrap()), r#""\ud83d\ude00""#);
        assert!(loads("{").is_err());
    }
}
