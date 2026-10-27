//! Translate Go's ASCII shorthand classes without disabling Unicode matching.
mod syntax;
use regex::bytes::{Regex, RegexBuilder};
use std::{borrow::Cow, io};
pub(super) fn compile(pattern: &str) -> io::Result<Regex> {
    let pattern = syntax::prepare(pattern)?;
    let mut translated = String::new();
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    let mut class_first = false;
    while let Some(c) = chars.next() {
        if c != '\\' {
            if in_class {
                match c {
                    '[' if chars.peek() == Some(&':') => {
                        translated.push('[');
                        for c in chars.by_ref() {
                            translated.push(c);
                            if c == ']' {
                                break;
                            }
                        }
                    }
                    '[' | '&' | '~' => {
                        translated.push('\\');
                        translated.push(c);
                    }
                    ']' if class_first => translated.push_str(r"\]"),
                    ']' => {
                        translated.push(c);
                        in_class = false;
                    }
                    '^' if class_first => {
                        translated.push(c);
                        continue;
                    }
                    '-' if class_first => translated.push_str(r"\-"),
                    _ => translated.push(c),
                }
                class_first = false;
                continue;
            }
            if c == '[' {
                in_class = true;
                class_first = true;
            }
            translated.push(c);
            continue;
        }
        class_first = false;
        let Some(escaped) = chars.next() else {
            return Err(io::Error::other("invalid processor regex"));
        };
        match escaped {
            'd' => translated.push_str("[0-9]"),
            'D' => translated.push_str("[^0-9]"),
            's' => translated.push_str(r"[\t\n\f\r ]"),
            'S' => translated.push_str(r"[^\t\n\f\r ]"),
            'w' => translated.push_str("[A-Za-z0-9_]"),
            'W' => translated.push_str("[^A-Za-z0-9_]"),
            'b' => translated.push_str(r"(?-u:\b)"),
            'B' => translated.push_str(r"(?-u:\B)"),
            'Q' => {
                let mut literal = String::new();
                while let Some(c) = chars.next() {
                    if c == '\\' && chars.peek() == Some(&'E') {
                        chars.next();
                        break;
                    }
                    literal.push(c);
                }
                translated.push_str(&regex::escape(&literal));
            }
            c => {
                translated.push('\\');
                translated.push(c);
            }
        }
    }
    // Rust has no surrogate scalars; these Go classes are empty or universal
    // over normalized UTF8, including when nested inside a larger class.
    let translated = translated
        .replace(r"\p{Cs}", r"[^\x{0}-\x{10FFFF}]")
        .replace(r"\P{Cs}", r"[\x{0}-\x{10FFFF}]");
    RegexBuilder::new(&translated)
        .octal(true)
        .nest_limit(250)
        .build()
        .map_err(|_| io::Error::other("invalid processor regex"))
}
/// Go regex consumes each invalid UTF-8 byte as a replacement rune.
pub(super) fn text(bytes: &[u8]) -> io::Result<Cow<'_, [u8]>> {
    if std::str::from_utf8(bytes).is_ok() {
        return Ok(Cow::Borrowed(bytes));
    }
    let mut out = Vec::new();
    let mut remaining = bytes;
    while !remaining.is_empty() {
        let (valid, invalid) = match std::str::from_utf8(remaining) {
            Ok(_) => (remaining.len(), 0),
            Err(e) => (
                e.valid_up_to(),
                e.error_len().unwrap_or(remaining.len() - e.valid_up_to()),
            ),
        };
        if out.len() + valid + invalid * 3 > super::MATERIALIZE_LIMIT {
            return Err(super::invalid_body(
                "regex input exceeds materialization limit",
            ));
        }
        out.extend_from_slice(&remaining[..valid]);
        for _ in 0..invalid {
            out.extend_from_slice("\u{fffd}".as_bytes());
        }
        remaining = &remaining[valid + invalid..];
    }
    Ok(Cow::Owned(out))
}

/// Translate ordered capture boundaries without an offset entry per input byte.
pub(super) struct Original<'a> {
    input: &'a [u8],
    raw: usize,
    normalized: usize,
    valid_end: usize,
}
impl<'a> Original<'a> {
    pub fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            raw: 0,
            normalized: 0,
            valid_end: 0,
        }
    }
    fn boundary(&mut self, target: usize) -> io::Result<usize> {
        if target < self.normalized {
            return Err(io::Error::other("unordered regex capture"));
        }
        while self.normalized < target {
            let rest = &self.input[self.raw..];
            if rest.is_empty() {
                return Err(io::Error::other("regex capture exceeds original input"));
            }
            if self.raw == self.valid_end {
                self.valid_end +=
                    std::str::from_utf8(rest).map_or_else(|e| e.valid_up_to(), |_| rest.len());
            }
            let valid = self.valid_end.saturating_sub(self.raw);
            if valid != 0 {
                let n = valid.min(target - self.normalized);
                self.raw += n;
                self.normalized += n;
            } else {
                if target - self.normalized < 3 {
                    return Err(io::Error::other("regex capture splits replacement rune"));
                }
                self.raw += 1;
                self.valid_end = self.raw;
                self.normalized += 3;
            }
        }
        Ok(self.raw)
    }
    pub fn capture(&mut self, range: std::ops::Range<usize>) -> io::Result<&'a [u8]> {
        let start = self.boundary(range.start)?;
        let end = self.boundary(range.end)?;
        Ok(&self.input[start..end])
    }
}

#[cfg(test)]
mod tests {
    use super::compile;
    #[test]
    fn approved_unicode_and_nesting_differences() {
        assert!(compile(&format!("a{}", "(?i)".repeat(10000))).is_err());
        let newly_assigned = "\u{16ea0}".as_bytes();
        assert!(compile(r"\p{Beria_Erfe}").is_err());
        for pattern in [r"\p{L}", r"\p{Assigned}"] {
            assert!(!compile(pattern).unwrap().is_match(newly_assigned));
        }
        assert!(compile(r"\p{L}").unwrap().is_match("α".as_bytes()));
        assert!(compile(&format!("{}a{}", "(".repeat(250), ")".repeat(250))).is_ok());
        assert!(compile(&format!("{}a{}", "(".repeat(251), ")".repeat(251))).is_err());
    }
}
