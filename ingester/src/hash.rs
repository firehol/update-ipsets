//! Stable lowercase digest encoding, independent of digest buffer wrappers.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(DIGITS[usize::from(byte >> 4)] as char);
        text.push(DIGITS[usize::from(byte & 15)] as char);
    }
    text
}
#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    #[test]
    fn digest_encoding_retains_leading_zeroes() {
        assert_eq!(super::hex(&[0, 1, 15, 16, 255]), "00010f10ff");
        assert_eq!(
            super::hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
