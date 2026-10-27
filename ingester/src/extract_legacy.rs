//! M1 line processors, following the existing Go streaming filters.
use crate::catalog::ProcessorStep;
use std::io;
#[derive(Clone, Copy)]
enum Step {
    Comments,
    Dshield,
}
pub struct Pipeline(Vec<Step>);
impl Pipeline {
    pub fn new(steps: &[ProcessorStep]) -> io::Result<Self> {
        let steps = steps
            .iter()
            .map(|s| match s.name.as_str() {
                "remove_comments" => Ok(Step::Comments),
                "dshield_format" => Ok(Step::Dshield),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "processor is not supported by M1",
                )),
            })
            .collect::<io::Result<_>>()?;
        Ok(Self(steps))
    }
    pub(crate) fn line(&self, line: &[u8], first: bool) -> Vec<u8> {
        let mut line = line.to_vec();
        if first && !self.0.is_empty() && line.starts_with(b"\xef\xbb\xbf") {
            line.drain(..3);
        }
        for step in &self.0 {
            let text = String::from_utf8_lossy(&line);
            let text = text.split('#').next().unwrap_or_default();
            let fields = text.split_whitespace().collect::<Vec<_>>();
            line = match step {
                Step::Comments => fields.join(" ").into_bytes(),
                Step::Dshield
                    if fields.len() >= 3
                        && fields[0]
                            .as_bytes()
                            .first()
                            .is_some_and(|b| (b'1'..=b'9').contains(b)) =>
                {
                    format!("{}/{}", fields[0], fields[2]).into_bytes()
                }
                Step::Dshield => Vec::new(),
            };
        }
        line
    }
}
