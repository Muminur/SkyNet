//! The subset of TOML 1.0 the brain's config files use, parsed by hand
//! (no new dependency): comments, `[table]` headers (one level), `key = value`
//! with bare, quoted and one-level dotted keys, basic and literal strings
//! (single and multi-line), integers, floats, booleans, arrays (multi-line)
//! and inline tables. Anything else (dates, nested table headers, arrays of
//! tables) is an error, never silently misread. An error names the line and
//! never repeats what is on it: it goes to a log, and a key may have been
//! pasted there. Tests: below and
//! `tests/toml_parity.rs` (documents parsed by Python's `tomllib`).

use serde_json::{Map, Number, Value};

struct P<'a> {
    s: &'a [u8],
    t: &'a str,
    i: usize,
    line: usize,
}

type R<T> = Result<T, String>;

pub fn parse(text: &str) -> R<Map<String, Value>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut p = P { s: text.as_bytes(), t: text, i: 0, line: 1 };
    let mut root = Map::new();
    let mut table: Option<String> = None;
    loop {
        p.blank();
        if p.i >= p.s.len() {
            break;
        }
        if p.s[p.i] == b'[' {
            p.i += 1;
            if p.peek() == Some(b'[') {
                return Err(p.err("arrays of tables are not supported"));
            }
            p.ws();
            let name = p.key()?;
            p.ws();
            if p.peek() == Some(b'.') {
                return Err(p.err("nested table headers are not supported"));
            }
            p.expect(b']')?;
            p.end_line()?;
            match root.get(&name) {
                Some(Value::Object(_)) | None => {}
                Some(_) => return Err(p.err("a key is defined twice")),
            }
            if root.contains_key(&name) && root[&name].as_object().is_some_and(|m| m.contains_key("\u{0}header")) {
                return Err(p.err("a table is defined twice"));
            }
            let entry = root.entry(name.clone()).or_insert_with(|| Value::Object(Map::new()));
            entry.as_object_mut().unwrap().insert("\u{0}header".into(), Value::Bool(true));
            table = Some(name);
            continue;
        }
        let (keys, value) = p.pair()?;
        p.end_line()?;
        let target = match &table {
            Some(t) => root.get_mut(t).and_then(Value::as_object_mut).unwrap(),
            None => &mut root,
        };
        insert(target, &keys, value).map_err(|e| p.err(&e))?;
    }
    for v in root.values_mut() {
        if let Value::Object(m) = v {
            m.remove("\u{0}header");
        }
    }
    Ok(root)
}

fn insert(target: &mut Map<String, Value>, keys: &[String], value: Value) -> Result<(), String> {
    let (last, path) = keys.split_last().unwrap();
    let mut t = target;
    for k in path {
        let e = t.entry(k.clone()).or_insert_with(|| Value::Object(Map::new()));
        t = e.as_object_mut().ok_or_else(|| "a key before a dot is not a table".to_string())?;
    }
    if t.contains_key(last) {
        return Err("a key is defined twice".to_string());
    }
    t.insert(last.clone(), value);
    Ok(())
}

impl P<'_> {
    fn err(&self, why: &str) -> String {
        format!("line {}: {why}", self.line)
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn expect(&mut self, c: u8) -> R<()> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(self.err(&format!("expected {:?}", c as char)))
        }
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }

    fn comment(&mut self) {
        if self.peek() == Some(b'#') {
            while !matches!(self.peek(), None | Some(b'\n')) {
                self.i += 1;
            }
        }
    }

    /// Blank lines, comments and line ends.
    fn blank(&mut self) {
        loop {
            self.ws();
            self.comment();
            match self.peek() {
                Some(b'\n') => {
                    self.i += 1;
                    self.line += 1;
                }
                Some(b'\r') if self.s.get(self.i + 1) == Some(&b'\n') => self.i += 1,
                _ => return,
            }
        }
    }

    fn end_line(&mut self) -> R<()> {
        self.ws();
        self.comment();
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => Ok(()),
            Some(b'\r') if self.s.get(self.i + 1) == Some(&b'\n') => Ok(()),
            _ => Err(self.err("expected the end of the line")),
        }
    }

    fn key(&mut self) -> R<String> {
        match self.peek() {
            Some(b'"') => self.basic_string(),
            Some(b'\'') => self.literal_string(),
            _ => {
                let start = self.i;
                while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
                    self.i += 1;
                }
                if start == self.i {
                    return Err(self.err("expected a key"));
                }
                Ok(self.t[start..self.i].to_string())
            }
        }
    }

    fn pair(&mut self) -> R<(Vec<String>, Value)> {
        let mut keys = vec![self.key()?];
        self.ws();
        while self.peek() == Some(b'.') {
            self.i += 1;
            self.ws();
            keys.push(self.key()?);
            self.ws();
        }
        self.expect(b'=')?;
        self.ws();
        let v = self.value(0)?;
        Ok((keys, v))
    }

    fn value(&mut self, depth: usize) -> R<Value> {
        if depth > 32 {
            return Err(self.err("nested too deep"));
        }
        match self.peek() {
            Some(b'"') => {
                if self.t[self.i..].starts_with("\"\"\"") {
                    self.multi_basic().map(Value::String)
                } else {
                    self.basic_string().map(Value::String)
                }
            }
            Some(b'\'') => {
                if self.t[self.i..].starts_with("'''") {
                    self.multi_literal().map(Value::String)
                } else {
                    self.literal_string().map(Value::String)
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut out = vec![];
                loop {
                    self.blank();
                    if self.peek() == Some(b']') {
                        self.i += 1;
                        return Ok(Value::Array(out));
                    }
                    out.push(self.value(depth + 1)?);
                    self.blank();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Value::Array(out));
                        }
                        _ => return Err(self.err("expected , or ] in an array")),
                    }
                }
            }
            Some(b'{') => {
                self.i += 1;
                let mut m = Map::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                    return Ok(Value::Object(m));
                }
                loop {
                    self.ws();
                    let (keys, v) = self.pair()?;
                    insert(&mut m, &keys, v).map_err(|e| self.err(&e))?;
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Value::Object(m));
                        }
                        _ => return Err(self.err("expected , or } in an inline table")),
                    }
                }
            }
            _ => self.scalar(),
        }
    }

    fn scalar(&mut self) -> R<Value> {
        let start = self.i;
        while matches!(self.peek(), Some(c) if !matches!(c, b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n' | b'#')) {
            self.i += 1;
        }
        let w = &self.t[start..self.i];
        match w {
            "true" => return Ok(Value::Bool(true)),
            "false" => return Ok(Value::Bool(false)),
            "inf" | "+inf" | "-inf" | "nan" | "+nan" | "-nan" => {
                return Err(self.err("inf and nan are not allowed in this config"));
            }
            _ => {}
        }
        let bad = || self.err("not a value (text needs quotes)");
        if w.is_empty() || w.contains("__") || w.starts_with('_') || w.ends_with('_') {
            return Err(bad());
        }
        let digits = w.replace('_', "");
        let body = digits.trim_start_matches(['+', '-']);
        if body.len() > 1 && body.starts_with('0') && !body.starts_with("0.") && !body.starts_with("0e") && !body.starts_with("0E") {
            return Err(bad()); // leading zeros (and 0x/0o/0b) are not in this subset
        }
        if body.chars().all(|c| c.is_ascii_digit()) && !body.is_empty() {
            return digits.parse::<i64>().map(|n| Value::Number(n.into())).map_err(|_| bad());
        }
        let ok = body.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
            && body.chars().next().is_some_and(|c| c.is_ascii_digit())
            && !body.contains(".e")
            && !body.ends_with('.');
        if ok && let Ok(f) = digits.parse::<f64>() && let Some(n) = Number::from_f64(f) {
            return Ok(Value::Number(n));
        }
        Err(bad())
    }

    fn basic_string(&mut self) -> R<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(c) = self.t[self.i..].chars().next() else { return Err(self.err("unterminated string")) };
            match c {
                '"' => {
                    self.i += 1;
                    return Ok(out);
                }
                '\\' => {
                    self.i += 1;
                    out.push(self.escape()?);
                }
                '\n' => return Err(self.err("a line break in a string")),
                c if (c as u32) < 0x20 && c != '\t' || c == '\u{7f}' => return Err(self.err("a control character in a string")),
                c => {
                    out.push(c);
                    self.i += c.len_utf8();
                }
            }
        }
    }

    fn escape(&mut self) -> R<char> {
        let e = self.peek().ok_or_else(|| self.err("bad escape"))?;
        self.i += 1;
        Ok(match e {
            b'"' => '"',
            b'\\' => '\\',
            b'n' => '\n',
            b't' => '\t',
            b'r' => '\r',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'u' | b'U' => {
                let n = if e == b'u' { 4 } else { 8 };
                let hex = self.t.get(self.i..self.i + n).ok_or_else(|| self.err("bad unicode escape"))?;
                self.i += n;
                u32::from_str_radix(hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| self.err("bad unicode escape"))?
            }
            _ => return Err(self.err("bad escape")),
        })
    }

    fn literal_string(&mut self) -> R<String> {
        self.expect(b'\'')?;
        let rest = &self.t[self.i..];
        let end = rest.find(['\'', '\n']).ok_or_else(|| self.err("unterminated string"))?;
        if rest.as_bytes()[end] == b'\n' {
            return Err(self.err("a line break in a string"));
        }
        let s = rest[..end].to_string();
        self.i += end + 1;
        Ok(s)
    }

    fn skip_first_newline(&mut self) {
        if self.t[self.i..].starts_with("\r\n") {
            self.i += 2;
            self.line += 1;
        } else if self.peek() == Some(b'\n') {
            self.i += 1;
            self.line += 1;
        }
    }

    fn multi_basic(&mut self) -> R<String> {
        self.i += 3;
        self.skip_first_newline();
        let mut out = String::new();
        loop {
            let rest = &self.t[self.i..];
            if rest.starts_with("\"\"\"") {
                // Up to two quotes may end the content right before the closing three.
                let n = rest.bytes().take_while(|b| *b == b'"').count().min(5);
                out.push_str(&"\"".repeat(n - 3));
                self.i += n;
                return Ok(out);
            }
            let Some(c) = rest.chars().next() else { return Err(self.err("unterminated string")) };
            match c {
                '\\' => {
                    self.i += 1;
                    // A line-ending backslash trims the whitespace that follows.
                    let after = &self.t[self.i..];
                    let trimmed = after.trim_start_matches([' ', '\t']);
                    if trimmed.starts_with('\n') || trimmed.starts_with("\r\n") {
                        let skip = after.len() - after.trim_start_matches([' ', '\t', '\r', '\n']).len();
                        self.line += after[..skip].matches('\n').count();
                        self.i += skip;
                    } else {
                        out.push(self.escape()?);
                    }
                }
                c => {
                    if c == '\n' {
                        self.line += 1;
                    }
                    out.push(c);
                    self.i += c.len_utf8();
                }
            }
        }
    }

    fn multi_literal(&mut self) -> R<String> {
        self.i += 3;
        self.skip_first_newline();
        let rest = &self.t[self.i..];
        let end = rest.find("'''").ok_or_else(|| self.err("unterminated string"))?;
        let extra = rest[end..].bytes().take_while(|b| *b == b'\'').count().min(5) - 3;
        let s = rest[..end + extra].to_string();
        self.line += s.matches('\n').count();
        self.i += end + extra + 3;
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_config_subset() {
        let doc = r#"
# a comment
provider = "openrouter:google/gemini-2.5-flash"  # trailing
max_turns = 8
max_seconds = 90.5
confirmations = false
exclude_bundle_ids = [
  "com.example.a",  # one
  'literal\path',
]
base_urls = { ollama = "http://localhost:11434/v1", "lm-studio" = "x" }
ollama.think = ["qwen3-vl:8b"]
note = """
two
lines"""

[keys]
openai = "MY_OPENAI_KEY"
"#;
        let v = parse(doc).unwrap();
        assert_eq!(
            Value::Object(v),
            json!({
                "provider": "openrouter:google/gemini-2.5-flash", "max_turns": 8, "max_seconds": 90.5,
                "confirmations": false, "exclude_bundle_ids": ["com.example.a", "literal\\path"],
                "base_urls": {"ollama": "http://localhost:11434/v1", "lm-studio": "x"},
                "ollama": {"think": ["qwen3-vl:8b"]}, "note": "two\nlines", "keys": {"openai": "MY_OPENAI_KEY"}
            })
        );
    }

    #[test]
    fn errors_are_errors() {
        for bad in [
            "a = ", "a = 1\na = 2", "a = \"x", "[t]\n[t]", "a = 01", "a = 1979-05-27", "[[t]]", "[a.b]", "a = 1 b",
            "a = nan", "= 1", "a = [1, 2", "a = \"\\q\"",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parse("a = -1_000\nb = 1e3\nc = '''x'y'''").unwrap()["a"], json!(-1000));
    }

    /// The brain prints these, and a key may have been pasted anywhere.
    #[test]
    fn an_error_names_the_line_and_never_what_is_on_it() {
        for bad in [
            "a = [madeupsecret0]", "a = madeupsecret0", "a = 0madeupsecret0", "a = 9madeupsecret0", "a = \"madeupsecret0", "a = 1 madeupsecret0",
            "madeupsecret0", "madeupsecret0 = 1\nmadeupsecret0 = 2", "madeupsecret0 = 1\nmadeupsecret0.b = 2",
            "[madeupsecret0]\n[madeupsecret0]", "madeupsecret0 = 1\n[madeupsecret0]", "a = { madeupsecret0 = 1, madeupsecret0 = 2 }",
        ] {
            let e = parse(&format!("\n{bad}")).unwrap_err();
            assert!(!e.contains("madeupsecret"), "{bad:?}: {e}");
            assert!(e.starts_with("line 2: ") || e.starts_with("line 3: "), "{bad:?}: {e}");
        }
    }
}
