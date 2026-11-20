//! The raw JSON text of one member of a line, exactly as received: an allowed tool call's
//! `updatedInput` echoes the ORIGINAL `input` byte for byte (serde_json in this tree has
//! neither `preserve_order` nor `arbitrary_precision` nor `raw_value`: a re-serialised
//! parse would reorder keys and turn big integers into floats).

use std::collections::HashSet;

struct Sc<'a> {
    s: &'a [u8],
    i: usize,
    /// Nesting of the value being read (bounded: [`MAX_DEPTH`]).
    depth: usize,
}

/// Deepest nesting `raw_member` reads (deeper: no member; serde_json stops at 128 first).
pub const MAX_DEPTH: usize = 256;

impl<'a> Sc<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        self.ws();
        (self.s.get(self.i) == Some(&c)).then(|| self.i += 1)
    }

    /// A string; returns its span including the quotes.
    fn string(&mut self) -> Option<(usize, usize)> {
        self.ws();
        let start = self.i;
        if self.s.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        while let Some(&c) = self.s.get(self.i) {
            self.i += 1;
            match c {
                b'\\' => self.i += 1,
                b'"' => return Some((start, self.i)),
                _ => {}
            }
        }
        None
    }

    /// Skip one value (checking duplicate keys in every object when `dups` is set);
    /// returns its span.
    fn value(&mut self, dups: &mut bool) -> Option<(usize, usize)> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let r = self.value_inner(dups);
        self.depth -= 1;
        r
    }

    fn value_inner(&mut self, dups: &mut bool) -> Option<(usize, usize)> {
        self.ws();
        let start = self.i;
        match *self.s.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut keys = HashSet::new();
                if self.eat(b'}').is_some() {
                    return Some((start, self.i));
                }
                loop {
                    let (a, b) = self.string()?;
                    let key: String = serde_json::from_slice(&self.s[a..b]).ok()?;
                    if !keys.insert(key) {
                        *dups = true;
                    }
                    self.eat(b':')?;
                    self.value(dups)?;
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b'}')?;
                    return Some((start, self.i));
                }
            }
            b'[' => {
                self.i += 1;
                if self.eat(b']').is_some() {
                    return Some((start, self.i));
                }
                loop {
                    self.value(dups)?;
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b']')?;
                    return Some((start, self.i));
                }
            }
            b'"' => self.string(),
            _ => {
                while self.i < self.s.len() && !matches!(self.s[self.i], b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                    self.i += 1;
                }
                (self.i > start).then_some((start, self.i))
            }
        }
    }
}

/// The raw text of the member at `path` (object keys from the top) in the JSON `text`.
/// `None` when it is missing, when any object on the way repeats that key, or when the
/// member itself contains a repeated key anywhere (ambiguous: never echoed).
pub fn raw_member<'a>(text: &'a str, path: &[&str]) -> Option<&'a str> {
    let mut sc = Sc { s: text.as_bytes(), i: 0, depth: 0 };
    let mut ignore = false;
    for (depth, want) in path.iter().enumerate() {
        sc.eat(b'{')?;
        let mut found: Option<(usize, usize)> = None;
        if sc.eat(b'}').is_none() {
            loop {
                let (a, b) = sc.string()?;
                let key: String = serde_json::from_slice(&sc.s[a..b]).ok()?;
                sc.eat(b':')?;
                let here = sc.i;
                let span = sc.value(&mut ignore)?;
                if key == *want {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((here, span.1));
                }
                if sc.eat(b',').is_some() {
                    continue;
                }
                sc.eat(b'}')?;
                break;
            }
        }
        let (a, _) = found?;
        // continue inside the member (or finish with it)
        sc.i = a;
        if depth + 1 == path.len() {
            let mut dups = false;
            let (s, e) = sc.value(&mut dups)?;
            return (!dups).then(|| &text[s..e]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_are_returned_byte_for_byte() {
        let l = r#"{"type":"control_request","request_id":"r9","request":{"subtype":"can_use_tool","input": {"z":1,"command":"a \"b\" \\ c","timeout":123456789012345678901234567890,"n":[1, 2.50e3,{"x":null}]} ,"tool_name":"Bash"}}"#;
        assert_eq!(raw_member(l, &["request", "input"]), Some(r#"{"z":1,"command":"a \"b\" \\ c","timeout":123456789012345678901234567890,"n":[1, 2.50e3,{"x":null}]}"#));
        assert_eq!(raw_member(l, &["request", "tool_name"]), Some(r#""Bash""#));
        assert_eq!(raw_member(l, &["request_id"]), Some(r#""r9""#));
        assert_eq!(raw_member(l, &["request", "missing"]), None);
        assert_eq!(raw_member(r#"{"request":{"input":{}}}"#, &["request", "input"]), Some("{}"));
        // escaped key names are compared decoded
        assert_eq!(raw_member(r#"{"request":{"input":[1]}}"#, &["request", "input"]), Some("[1]"));
    }

    #[test]
    fn repeated_keys_are_never_echoed() {
        assert_eq!(raw_member(r#"{"request":{"input":{"command":"ls","command":"rm -rf ~"}}}"#, &["request", "input"]), None);
        assert_eq!(raw_member(r#"{"request":{"input":{"a":{"b":1,"b":2}}}}"#, &["request", "input"]), None);
        assert_eq!(raw_member(r#"{"request":{"input":{"a":1},"input":{"a":2}}}"#, &["request", "input"]), None);
        assert_eq!(raw_member(r#"{"request":{"input":{"a":1}},"request":{"input":{"a":2}}}"#, &["request", "input"]), None);
        assert_eq!(raw_member("not json", &["x"]), None);
        assert_eq!(raw_member(r#"{"request":{"input":{"a":"#, &["request", "input"]), None);
    }
}
