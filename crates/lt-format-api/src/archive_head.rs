//! Bounded header checks shared by the reader and archive worker.

/// Recognises a TAR header, including ones written before the ustar tag.
#[must_use]
pub fn tar(head: &[u8]) -> bool {
    const CHECKSUM: std::ops::Range<usize> = 148..156;
    let Some(header) = head.get(..512) else {
        return false;
    };
    if header[156] != 0 && !header[156].is_ascii_alphanumeric() {
        return false;
    }
    let field = &header[CHECKSUM];
    let leading_spaces = field.iter().take_while(|&&byte| byte == b' ').count();
    let field = &field[leading_spaces..];
    let digits = field
        .iter()
        .take_while(|&&byte| (b'0'..=b'7').contains(&byte))
        .count();
    if digits == 0 || !field[digits..].iter().all(|&byte| matches!(byte, 0 | b' ')) {
        return false;
    }
    let expected = field[..digits]
        .iter()
        .fold(0_i32, |value, &digit| value * 8 + i32::from(digit - b'0'));
    // Some older TAR writers added signed bytes instead of unsigned bytes.
    let mut unsigned = 0;
    let mut signed = 0;
    for (offset, &byte) in header.iter().enumerate() {
        let byte = if CHECKSUM.contains(&offset) {
            b' '
        } else {
            byte
        };
        unsigned += i32::from(byte);
        signed += i32::from(i8::from_ne_bytes([byte]));
    }
    expected == unsigned || expected == signed
}

/// Recognises an LHA or LArc header before handing it to the archive reader.
#[must_use]
pub fn lha(head: &[u8]) -> bool {
    let Some(header) = head.get(..22) else {
        return false;
    };
    let level = header[20];
    let known_method = match &header[2..7] {
        [b'-', b'l', b'h', b'0'..=b'7' | b'd', b'-'] => {
            level == 0 || (level <= 3 && header[19] == 0x20)
        }
        [b'-', b'l', b'z', b'4' | b'5' | b's', b'-'] => level == 0,
        _ => false,
    };
    if header[0] == 0 || !known_method {
        return false;
    }
    match level {
        0 | 1 => {
            let size = usize::from(header[0]) + 2;
            let name_len = usize::from(header[21]);
            let name_end = 22 + name_len;
            // Some level-0 writers omitted the two-byte member CRC.
            let name_fits = if level == 0 {
                size == name_end || (name_len <= 221 && size >= name_end + 2)
            } else {
                name_len <= 230 && size >= name_end + 5
            };
            name_fits
                && head.get(2..size).is_some_and(|bytes| {
                    bytes.iter().copied().fold(0, u8::wrapping_add) == header[1]
                })
        }
        2 => head.len() >= 26 && u16::from_le_bytes([header[0], header[1]]) >= 26,
        3 => match head.get(24..28) {
            Some(&[a, b, c, d]) => {
                head.len() >= 32
                    && header[..2] == [4, 0]
                    && (32..=65_536).contains(&u32::from_le_bytes([a, b, c, d]))
            }
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{lha, tar};

    #[test]
    fn tar_accepts_a_legacy_signed_checksum() {
        let mut header = [0; 512];
        header[..2].copy_from_slice(&[b'a', 0xe9]);
        header[148..156].copy_from_slice(b"000512\0 ");
        assert!(tar(&header));
    }

    #[test]
    fn tar_requires_a_valid_checksum_field() {
        let mut header = [0; 512];
        header[0] = b'a';
        for checksum in [b"000541\0 ", b"000541 \0", b"   541 \0"] {
            header[148..156].copy_from_slice(checksum);
            assert!(tar(&header));
        }
        header[0] = b'b';
        assert!(!tar(&header));
        header[155] = b'a';
        header[0] = b'a';
        assert!(!tar(&header));
    }

    #[test]
    fn lha_requires_a_known_method_and_compatible_header() {
        let mut header = [0_u8; 27];
        header[0] = 20;
        header[2..7].copy_from_slice(b"-lz4-");
        header[1] = header[2..22].iter().copied().fold(0, u8::wrapping_add);
        assert!(lha(&header));
        assert!(!lha(&header[..7]));
        header[20] = 1;
        assert!(!lha(&header));
        header[2..7].copy_from_slice(b"-lh5-");
        assert!(!lha(&header));
        header[19] = 0x20;
        header[0] = 25;
        header[1] = header[2..].iter().copied().fold(0, u8::wrapping_add);
        assert!(lha(&header));
        header[0] = 0;
        assert!(!lha(&header));
    }

    #[test]
    fn lha_validates_the_header_size_and_legacy_checksum() {
        let mut header = [0_u8; 32];
        header[2..7].copy_from_slice(b"-lh0-");
        header[19] = 0x20;
        header[21] = 1;
        header[22] = b'a';
        for (level, size) in [(0, 25), (1, 28)] {
            header[20] = level;
            header[0] = u8::try_from(size - 2).unwrap();
            header[1] = header[2..size].iter().copied().fold(0, u8::wrapping_add);
            assert!(lha(&header[..size]));
            assert!(!lha(&header[..size - 1]));
            header[1] = header[1].wrapping_add(1);
            assert!(!lha(&header[..size]));
        }

        header[20] = 2;
        header[0] = 26;
        header[1] = 0;
        assert!(lha(&header));
        header[0] = 25;
        assert!(!lha(&header));

        header[20] = 3;
        header[0] = 4;
        header[24..28].copy_from_slice(&32_u32.to_le_bytes());
        assert!(lha(&header));
        header[0] = 3;
        assert!(!lha(&header));
    }
}
