//! Normalize Go grouping and repeat syntax before Rust regex compilation.
#[path = "properties.rs"]
mod properties;
use std::{io, iter::Peekable, str::Chars};
type Input<'a> = Peekable<Chars<'a>>;
fn invalid() -> io::Error {
    io::Error::other("invalid processor regex")
}
#[derive(Default)]
struct Frame {
    wrappers: usize,
    flags: [bool; 4],
    start: usize,
    group_start: usize,
    maximum: u32,
    last: u32,
    atom: bool,
    repeated: bool,
    lazy: bool,
}
impl Frame {
    fn directive(&mut self, out: &mut String, prefix: &str) -> io::Result<()> {
        if prefix.is_empty() {
            return self.barrier(out);
        }
        if self.atom {
            self.wrapper()?;
            let names = ['i', 'm', 's', 'U'];
            let yes: String = names
                .iter()
                .zip(self.flags)
                .filter_map(|(&c, enabled)| enabled.then_some(c))
                .collect();
            let no: String = names
                .iter()
                .zip(self.flags)
                .filter_map(|(&c, enabled)| (!enabled).then_some(c))
                .collect();
            let bits = if no.is_empty() {
                yes
            } else {
                format!("{yes}-{no}")
            };
            let atom = out.split_off(self.start);
            out.push_str(prefix);
            self.start = out.len();
            out.push_str(&format!("(?{bits}:{atom})"));
            self.repeated = false;
            self.lazy = false;
        } else {
            out.push_str(prefix);
        }
        self.flags = flags(self.flags, prefix);
        Ok(())
    }
    fn atom(&mut self, weight: u32, start: usize) {
        self.wrappers = 0;
        self.start = start;
        self.maximum = self.maximum.max(self.last);
        self.last = weight;
        self.atom = true;
        self.repeated = false;
        self.lazy = false;
    }
    fn wrapper(&mut self) -> io::Result<()> {
        self.wrappers += 1;
        if self.wrappers > 250 {
            return Err(invalid());
        }
        Ok(())
    }
    fn barrier(&mut self, out: &mut String) -> io::Result<()> {
        if self.repeated {
            self.wrapper()?;
            // Go permits another repeat across a zero-width syntax directive.
            out.insert_str(self.start, "(?:");
            out.push(')');
            self.repeated = false;
            self.lazy = false;
        }
        Ok(())
    }
    fn repeat(&mut self, multiplier: u32) -> io::Result<()> {
        if !self.atom || self.repeated {
            return Err(invalid());
        }
        self.last = self.last.saturating_mul(multiplier);
        if self.last > 1000 {
            return Err(invalid());
        }
        self.repeated = true;
        self.lazy = true;
        Ok(())
    }
}
fn flags(mut current: [bool; 4], prefix: &str) -> [bool; 4] {
    if !prefix.starts_with("(?") {
        return current;
    }
    let mut enabled = true;
    for c in prefix[2..].chars() {
        if c == '-' {
            enabled = false;
        }
        if let Some(index) = ['i', 'm', 's', 'U'].iter().position(|&name| c == name) {
            current[index] = enabled;
        }
    }
    current
}
#[derive(Default)]
struct Class {
    last: Option<(u32, usize)>,
    range: Option<(u32, usize)>,
}
impl Class {
    fn union(&mut self) -> io::Result<()> {
        if self.range.is_some() {
            return Err(invalid());
        }
        self.last = None;
        Ok(())
    }
    fn literal(&mut self, out: &mut String, value: u32) -> io::Result<()> {
        if let Some((from, start)) = self.range.take() {
            if from > value {
                return Err(invalid());
            }
            out.truncate(start);
            let from = if (0xd800..=0xdfff).contains(&from) {
                0xe000
            } else {
                from
            };
            let to = if (0xd800..=0xdfff).contains(&value) {
                0xd7ff
            } else {
                value
            };
            if from > to {
                out.push_str(r"\p{Cs}");
            } else {
                out.push_str(&format!(r"\x{{{from:x}}}-\x{{{to:x}}}"));
            }
            self.last = None;
        } else {
            self.last = Some((value, out.len()));
            literal(out, value);
        }
        Ok(())
    }
}
fn literal(out: &mut String, value: u32) {
    if (0xd800..=0xdfff).contains(&value) {
        out.push_str(r"\p{Cs}");
    } else {
        out.push_str(&format!(r"\x{{{value:x}}}"));
    }
}
fn hex(chars: &mut Input<'_>) -> io::Result<u32> {
    let braced = chars.peek() == Some(&'{');
    if braced {
        chars.next();
    }
    let mut value = 0u32;
    let mut count = 0;
    loop {
        let c = chars.next().ok_or_else(invalid)?;
        if braced && c == '}' {
            if count == 0 {
                return Err(invalid());
            }
            break;
        }
        let digit = c.to_digit(16).ok_or_else(invalid)?;
        value = value
            .checked_mul(16)
            .and_then(|v| v.checked_add(digit))
            .ok_or_else(invalid)?;
        if value > 0x10ffff {
            return Err(invalid());
        }
        count += 1;
        if !braced && count == 2 {
            break;
        }
    }
    Ok(value)
}
pub(super) fn prepare(pattern: &str) -> io::Result<String> {
    let mut chars = pattern.chars().peekable();
    let mut out = String::new();
    let mut frames = vec![Frame::default()];
    let mut class = false;
    let mut first = false;
    let mut class_state = Class::default();
    while let Some(c) = chars.next() {
        let start = out.len();
        let nesting = frames.len();
        let frame = frames.last_mut().expect("root frame");
        if c == '\\' {
            let escaped = chars.next().ok_or_else(invalid)?;
            if escaped == 'Q' {
                if class {
                    return Err(invalid());
                }
                let mut any = false;
                while let Some(c) = chars.next() {
                    if c == '\\' && chars.peek() == Some(&'E') {
                        chars.next();
                        break;
                    }
                    any = true;
                    frame.atom(1, out.len());
                    literal(&mut out, c as u32);
                }
                if !any {
                    frame.barrier(&mut out)?;
                }
                continue;
            }
            if matches!(escaped, 'u' | 'U') || !escaped.is_ascii() {
                return Err(invalid());
            }
            if class && matches!(escaped, 'p' | 'P' | 'd' | 'D' | 's' | 'S' | 'w' | 'W') {
                class_state.union()?;
            }
            let mut value = None;
            if matches!(escaped, 'p' | 'P') {
                let mut name = String::new();
                if chars.peek() == Some(&'{') {
                    chars.next();
                    loop {
                        let c = chars.next().ok_or_else(invalid)?;
                        if c == '}' {
                            break;
                        }
                        name.push(c);
                    }
                } else {
                    name.push(chars.next().ok_or_else(invalid)?);
                }
                let inverse = name.starts_with('^');
                let name = name.strip_prefix('^').unwrap_or(&name);
                let canonical: String = name
                    .chars()
                    .filter(|c| !matches!(c, '_' | '-' | ' '))
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let index = properties::NAMES
                    .binary_search_by_key(&canonical.as_str(), |&(name, _)| name)
                    .map_err(|_| invalid())?;
                let escape = if (escaped == 'P') ^ inverse { 'P' } else { 'p' };
                out.push_str(&format!("\\{escape}{{{}}}", properties::NAMES[index].1));
            } else if ('0'..='7').contains(&escaped) {
                let mut value = escaped as u32 - '0' as u32;
                let mut n = 1;
                while n < 3 && chars.peek().is_some_and(|c| ('0'..='7').contains(c)) {
                    value = value * 8 + chars.next().expect("peeked digit") as u32 - '0' as u32;
                    n += 1;
                }
                if n == 1 && escaped != '0' {
                    return Err(invalid());
                }
                if class {
                    class_state.literal(&mut out, value)?;
                } else {
                    literal(&mut out, value);
                }
            } else if escaped == 'x' {
                value = Some(hex(&mut chars)?);
            } else if !escaped.is_ascii_alphanumeric() {
                value = Some(escaped as u32);
            } else if matches!(escaped, 'a' | 'f' | 'n' | 'r' | 't' | 'v') {
                value = Some(match escaped {
                    'a' => 7,
                    'f' => 12,
                    'n' => 10,
                    'r' => 13,
                    't' => 9,
                    _ => 11,
                });
            } else {
                out.push('\\');
                out.push(escaped);
                if class && !matches!(escaped, 'd' | 'D' | 's' | 'S' | 'w' | 'W') {
                    return Err(invalid());
                }
            }
            if let Some(value) = value {
                if class {
                    class_state.literal(&mut out, value)?;
                } else {
                    literal(&mut out, value);
                }
            }
            if !class {
                frame.atom(1, start);
            }
            first = false;
            continue;
        }
        if class {
            if c == '[' && chars.peek() == Some(&':') {
                class_state.union()?;
                out.push(c);
                for c in chars.by_ref() {
                    out.push(c);
                    if c == ']' {
                        break;
                    }
                }
            } else if c == ']' && !first {
                class = false;
                out.push(c);
            } else if c == '^' && first && out.ends_with('[') {
                out.push(c);
                continue;
            } else if c == '-' && class_state.last.is_some() && chars.peek() != Some(&']') {
                class_state.range = class_state.last.take();
                out.push('-');
            } else {
                class_state.literal(&mut out, c as u32)?;
            }
            first = false;
            continue;
        }
        match c {
            '[' => {
                class = true;
                class_state = Class::default();
                first = true;
                frame.atom(1, start);
                out.push(c);
            }
            '(' => {
                let prefix = if chars.peek() == Some(&'?') {
                    chars.next();
                    group(&mut chars)?
                } else {
                    "(".into()
                };
                if prefix.ends_with(')') || prefix.is_empty() {
                    frame.directive(&mut out, &prefix)?;
                } else {
                    if nesting > 250 {
                        return Err(invalid());
                    }
                    let flags = flags(frame.flags, &prefix);
                    out.push_str(&prefix);
                    frames.push(Frame {
                        flags,
                        group_start: start,
                        ..Frame::default()
                    });
                }
            }
            ')' => {
                if frames.len() == 1 {
                    return Err(invalid());
                }
                let child = frames.pop().expect("child frame");
                frames
                    .last_mut()
                    .expect("parent frame")
                    .atom(child.maximum.max(child.last).max(1), child.group_start);
                out.push(c);
            }
            '|' => {
                frame.maximum = frame.maximum.max(frame.last);
                frame.last = 0;
                frame.atom = false;
                frame.repeated = false;
                out.push(c);
            }
            '*' | '+' | '?' => {
                if c == '?' && frame.repeated && frame.lazy {
                    frame.lazy = false;
                } else {
                    frame.repeat(1)?;
                }
                out.push(c);
            }
            '{' => {
                if let Some((next, text, min, max)) = repetition(chars.clone()) {
                    if min > 1000 || max.is_some_and(|max| max > 1000 || max < min) {
                        return Err(invalid());
                    }
                    frame.repeat(max.unwrap_or(min.max(1)))?;
                    chars = next;
                    out.push('{');
                    out.push_str(&text);
                } else {
                    frame.atom(1, start);
                    out.push_str(r"\{");
                }
            }
            _ => {
                frame.atom(1, start);
                out.push(c);
            }
        }
    }
    if frames.len() != 1 || class {
        return Err(invalid());
    }
    Ok(out)
}
fn group(chars: &mut Input<'_>) -> io::Result<String> {
    if chars.peek() == Some(&'P') {
        chars.next();
        if chars.peek() != Some(&'<') {
            return Err(invalid());
        }
    }
    if chars.peek() == Some(&'<') {
        chars.next();
        let mut count = 0;
        loop {
            let c = chars.next().ok_or_else(invalid)?;
            if c == '>' {
                break;
            }
            if !c.is_ascii_alphanumeric() && c != '_' {
                return Err(invalid());
            }
            count += 1;
        }
        if count == 0 {
            return Err(invalid());
        }
        return Ok("(".into());
    }
    let mut flags = [None; 4];
    let mut negative = false;
    let mut after_minus = false;
    loop {
        let c = chars.next().ok_or_else(invalid)?;
        if matches!(c, ')' | ':') {
            if negative && !after_minus {
                return Err(invalid());
            }
            let names = ['i', 'm', 's', 'U'];
            let yes: String = names
                .iter()
                .zip(flags)
                .filter_map(|(&c, b)| (b == Some(true)).then_some(c))
                .collect();
            let no: String = names
                .iter()
                .zip(flags)
                .filter_map(|(&c, b)| (b == Some(false)).then_some(c))
                .collect();
            let bits = if no.is_empty() {
                yes
            } else {
                format!("{yes}-{no}")
            };
            return Ok(if bits.is_empty() && c == ')' {
                String::new()
            } else {
                format!("(?{bits}{c}")
            });
        }
        if c == '-' {
            if negative {
                return Err(invalid());
            }
            negative = true;
            continue;
        }
        let index = match c {
            'i' => 0,
            'm' => 1,
            's' => 2,
            'U' => 3,
            _ => return Err(invalid()),
        };
        flags[index] = Some(!negative);
        if negative {
            after_minus = true;
        }
    }
}
fn number(chars: &mut Input<'_>, out: &mut String) -> Option<u32> {
    let first = *chars.peek()?;
    if !first.is_ascii_digit() {
        return None;
    }
    let mut value = 0u32;
    let mut n = 0;
    while chars.peek().is_some_and(char::is_ascii_digit) {
        let c = chars.next()?;
        out.push(c);
        value = (value.saturating_mul(10) + c as u32 - '0' as u32).min(1001);
        n += 1;
    }
    if first == '0' && n > 1 {
        None
    } else {
        Some(value)
    }
}
fn repetition(mut chars: Input<'_>) -> Option<(Input<'_>, String, u32, Option<u32>)> {
    let mut text = String::new();
    let min = number(&mut chars, &mut text)?;
    let max = if chars.peek() == Some(&',') {
        text.push(chars.next()?);
        if chars.peek() == Some(&'}') {
            None
        } else {
            Some(number(&mut chars, &mut text)?)
        }
    } else {
        Some(min)
    };
    if chars.next()? != '}' {
        return None;
    }
    text.push('}');
    Some((chars, text, min, max))
}
