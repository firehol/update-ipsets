//! Diagnostic output must never terminate ingestion when a pipe closes.
use std::{fmt, io::Write};
pub fn line(writer: &mut impl Write, message: fmt::Arguments<'_>) {
    let _ = writer.write_fmt(message);
    let _ = writer.write_all(b"\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    #[test]
    fn broken_output_is_nonfatal() {
        line(&mut Broken, format_args!("test {}", 42));
    }
}
