//! The existing downloader's curl-like option subset; no shell execution.
use std::collections::BTreeMap;
#[derive(Default)]
pub(super) struct Options {
    pub data: String,
    pub method: String,
    pub referer: String,
    pub user: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub no_validator: bool,
}
impl Options {
    pub fn parse(text: &str) -> Self {
        let words = words(text);
        let mut words = words.iter();
        let mut out = Self::default();
        while let Some(word) = words.next() {
            let (kind, value) = match word.as_str() {
                "--data" | "-d" | "--data-raw" => ("data", words.next().map(String::as_str)),
                "--request" | "-X" => ("request", words.next().map(String::as_str)),
                "--referer" => ("referer", words.next().map(String::as_str)),
                "--user" | "-u" => ("user", words.next().map(String::as_str)),
                "--header" | "-H" => ("header", words.next().map(String::as_str)),
                _ => {
                    if let Some((key, value)) = word.split_once('=') {
                        (
                            match key {
                                "--data" => "data",
                                "--request" => "request",
                                "--referer" => "referer",
                                "--user" => "user",
                                _ => continue,
                            },
                            Some(value),
                        )
                    } else {
                        continue;
                    }
                }
            };
            let Some(value) = value else {
                continue;
            };
            match kind {
                "data" => out.data = value.into(),
                "request" => out.method = value.into(),
                "referer" => out.referer = value.into(),
                "user" => out.user = Some(value.into()),
                "header" if matches!(word.as_str(), "-H" | "--header") => {
                    if let Some((key, value)) = value.split_once(':') {
                        let key = key.trim();
                        if ureq::http::HeaderName::from_bytes(key.as_bytes()).is_ok() {
                            out.headers.insert(key.into(), value.trim().into());
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for c in text.chars() {
        if escaped {
            current.push(c);
            escaped = false;
        } else if c == '\\' && quote != Some('\'') {
            escaped = true;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                current.push(c);
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if matches!(c, ' ' | '\t' | '\n') {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}
pub(super) fn basic(user: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let user = if user.contains(':') {
        user.to_owned()
    } else {
        format!("{user}:")
    };
    let mut out = String::from("Basic ");
    for block in user.as_bytes().chunks(3) {
        let a = block[0];
        let b = block.get(1).copied().unwrap_or(0);
        let c = block.get(2).copied().unwrap_or(0);
        out.push(TABLE[usize::from(a >> 2)] as char);
        out.push(TABLE[usize::from((a & 3) << 4 | b >> 4)] as char);
        out.push(if block.len() > 1 {
            TABLE[usize::from((b & 15) << 2 | c >> 6)] as char
        } else {
            '='
        });
        out.push(if block.len() > 2 {
            TABLE[usize::from(c & 63)] as char
        } else {
            '='
        });
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quoted_options_preserve_literals_and_last_data() {
        let options = Options::parse(
            r#"--data 'a=1' --data=last --request post -H 'Authorization: ${KEY}' -H 'bad name: x' --header=Ignored:x --user user:pass"#,
        );
        assert_eq!(options.data, "last");
        assert_eq!(options.method, "post");
        assert_eq!(options.headers["Authorization"], "${KEY}");
        assert_eq!(options.headers.len(), 1);
        assert_eq!(basic("user:pass"), "Basic dXNlcjpwYXNz");
        assert_eq!(basic("a"), "Basic YTo=");
        assert_eq!(basic(""), "Basic Og==");
        assert_eq!(
            words("a '' b\\ c 'unterminated"),
            vec!["a", "b c", "unterminated"]
        );
    }
}
