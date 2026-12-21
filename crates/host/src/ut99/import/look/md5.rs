//! MD5 of a renderer binary, only to look it up in ACE's file list, which
//! names files by MD5. Not used for any security decision: a match picks the
//! formulas the old renderer used, and nothing of that binary is ever run or
//! copied.

use ::md5::{Digest, Md5};

/// Lower-case hex MD5 of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    Md5::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::hex;

    #[test]
    fn rfc_1321_test_suite() {
        let cases = [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (
                "abcdefghijklmnopqrstuvwxyz",
                "c3fcd3d76192e4007dfb496cca67e13b",
            ),
        ];
        for (text, md5) in cases {
            assert_eq!(hex(text.as_bytes()), md5, "{text:?}");
        }
    }
}
