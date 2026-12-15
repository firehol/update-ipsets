//! Keep accepted-file I/O distinct from parser and decompressor failures.
use iprange_livedb::CancellationToken;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};
// Read::read_exact, BufRead::read_until and io::copy retry Interrupted indefinitely.
#[derive(Debug)]
struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("provider cancelled")
    }
}
impl std::error::Error for Cancelled {}
pub(super) fn check(token: &CancellationToken) -> io::Result<()> {
    if token.is_cancelled() {
        Err(io::Error::other(Cancelled))
    } else {
        Ok(())
    }
}
pub(super) fn restore_cancel(error: io::Error) -> io::Error {
    if error.get_ref().is_some_and(|e| e.is::<Cancelled>()) {
        io::Error::new(io::ErrorKind::Interrupted, Cancelled)
    } else {
        error
    }
}
#[derive(Debug)]
struct RawFailure(io::Error);
impl std::fmt::Display for RawFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for RawFailure {}
fn raw(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), RawFailure(error))
}
pub(super) fn decode(error: io::Error) -> io::Error {
    if error
        .get_ref()
        .is_some_and(|e| e.is::<RawFailure>() || e.is::<Cancelled>())
        || crate::extract::input_failure(&error).is_some()
        || error.kind() == io::ErrorKind::Interrupted
    {
        error
    } else {
        crate::provider::invalid("invalid compressed provider input")
    }
}
pub(super) fn zip(error: zip::result::ZipError) -> io::Error {
    match error {
        zip::result::ZipError::Io(error) => decode(error),
        _ => crate::provider::invalid("invalid provider ZIP"),
    }
}
pub(super) struct Raw(pub File, pub CancellationToken);
impl Read for Raw {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        check(&self.1)?;
        self.0.read(out).map_err(raw)
    }
}
impl Seek for Raw {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        self.0.seek(p).map_err(raw)
    }
}
pub(super) struct Parsed<R>(pub R);
impl<R: Read> Read for Parsed<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.0.read(out).map_err(decode)
    }
}
pub(super) fn gzip(
    file: File,
    token: &CancellationToken,
) -> Parsed<flate2::read::MultiGzDecoder<Raw>> {
    Parsed(flate2::read::MultiGzDecoder::new(Raw(file, token.clone())))
}
