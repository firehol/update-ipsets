//! Go JSON Unicode repair and the narrow case-insensitive Blueliv schema.
use super::{invalid_body, regexp};
use serde::{
    de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{borrow::Cow, fmt, io};
const MAX_DEPTH: usize = 127;

pub(super) fn decode<T: de::DeserializeOwned>(input: &[u8]) -> io::Result<T> {
    let input = normalize(input)?;
    serde_json::from_slice(&input).map_err(|_| invalid_body("invalid JSON input"))
}
fn normalize(input: &[u8]) -> io::Result<Cow<'_, [u8]>> {
    let mut input = regexp::text(input)?;
    let mut quoted = false;
    let mut depth = 0usize;
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            b'[' | b'{' if !quoted => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(invalid_body("JSON nesting exceeds 127 containers"));
                }
                i += 1;
            }
            b']' | b'}' if !quoted => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'"' => {
                quoted = !quoted;
                i += 1;
            }
            b'\\' if quoted => {
                if let Some(unit) = unit(&input[i..]) {
                    if (0xd800..=0xdfff).contains(&unit) {
                        if unit <= 0xdbff
                            && self::unit(&input[i + 6..])
                                .is_some_and(|v| (0xdc00..=0xdfff).contains(&v))
                        {
                            i += 12;
                            continue;
                        }
                        input.to_mut()[i..i + 6].copy_from_slice(b"\\ufffd");
                    }
                    i += 6;
                } else {
                    i += 2;
                }
            }
            _ => i += 1,
        }
    }
    Ok(input)
}
fn unit(bytes: &[u8]) -> Option<u16> {
    if !bytes.starts_with(b"\\u") || bytes.len() < 6 {
        return None;
    }
    bytes[2..6].iter().try_fold(0u16, |v, &b| {
        Some(v * 16 + (b as char).to_digit(16)? as u16)
    })
}
// Go's Unicode simple folding admits long-s for an ASCII field's s.
fn field(key: &str, expected: &str) -> bool {
    key.chars()
        .map(|c| {
            if c == '\u{17f}' {
                's'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .eq(expected.chars())
}
pub(super) struct Payload {
    pub items: Option<Vec<Option<Item>>>,
}
pub(super) struct Item {
    pub ip: Option<String>,
}
impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Payload;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Payload, M::Error> {
                let mut items = Vec::new();
                let mut length = 0;
                while let Some(key) = map.next_key::<String>()? {
                    if field(&key, "crimeservers") {
                        map.next_value_seed(Items(&mut items, &mut length))?;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                items.truncate(length);
                Ok(Payload { items: Some(items) })
            }
        }
        deserializer.deserialize_map(Fields)
    }
}
// Duplicate arrays reuse Go struct slots until the enclosing object is finished.
struct Items<'a>(&'a mut Vec<Option<Item>>, &'a mut usize);
impl<'de> DeserializeSeed<'de> for Items<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_option(self)
    }
}
impl<'de> Visitor<'de> for Items<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("array or null")
    }
    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        self.0.clear();
        *self.1 = 0;
        Ok(())
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.visit_none()
    }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut n = 0;
        loop {
            if n == self.0.len() {
                self.0.push(None);
            }
            if seq.next_element_seed(Slot(&mut self.0[n]))?.is_none() {
                break;
            }
            n += 1;
        }
        *self.1 = n;
        if n == 0 {
            self.0.clear();
        }
        Ok(())
    }
}
struct Slot<'a>(&'a mut Option<Item>);
impl<'de> DeserializeSeed<'de> for Slot<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_option(self)
    }
}
impl<'de> Visitor<'de> for Slot<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("object or null")
    }
    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let item = self.0.get_or_insert(Item { ip: None });
        while let Some(key) = map.next_key::<String>()? {
            if field(&key, "ip") {
                item.ip = map.next_value()?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_depth_bound_ignores_quoted_and_escaped_brackets() {
        for n in [126, 127, 128] {
            let input = format!("{}0{}", "[".repeat(n), "]".repeat(n));
            let result = decode::<serde_json::Value>(input.as_bytes());
            assert_eq!(result.is_ok(), n <= MAX_DEPTH);
            if let Err(error) = result {
                assert_eq!(
                    super::super::input_failure(&error),
                    Some("JSON nesting exceeds 127 containers")
                );
            }
        }
        let quoted = serde_json::to_vec(&format!(
            "quoted \\\" {}{}",
            "[".repeat(1024),
            "{".repeat(1024)
        ))
        .unwrap();
        assert!(decode::<String>(&quoted).is_ok());
    }
}
