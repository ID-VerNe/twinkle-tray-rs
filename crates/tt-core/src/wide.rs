//! Pure-Rust UTF-16 null-terminated string conversion helpers for Win32 wide APIs.

/// Encodes `s` as a null-terminated UTF-16 `Vec<u16>` suitable for Win32 `PCWSTR` APIs.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Writes `s` as UTF-16 code units into fixed-size `buf`, always writing a trailing `0`
/// when `buf` is non-empty (truncating if `s` exceeds `buf.len() - 1` code units).
pub fn write_wide_null(s: &str, buf: &mut [u16]) {
    if buf.is_empty() {
        return;
    }
    let max_units = buf.len() - 1;
    let mut len = 0;
    for unit in s.encode_utf16().take(max_units) {
        buf[len] = unit;
        len += 1;
    }
    buf[len] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_wide_null_handles_empty_ascii_and_unicode() {
        assert_eq!(to_wide_null(""), vec![0]);
        assert_eq!(
            to_wide_null("ABC"),
            vec![b'A' as u16, b'B' as u16, b'C' as u16, 0]
        );

        // Multi-byte UTF-8 including a non-BMP emoji (UTF-16 surrogate pair)
        let s = "é😀";
        let expected: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        assert_eq!(to_wide_null(s), expected);
        assert_eq!(expected.len(), 4); // 1 unit for 'é' + 2 surrogate units + NUL
    }

    #[test]
    fn write_wide_null_handles_empty_and_zero_length_buffers() {
        let mut empty: [u16; 0] = [];
        write_wide_null("hello", &mut empty);

        let mut single = [0xFFFFu16; 1];
        write_wide_null("hello", &mut single);
        assert_eq!(single, [0]);

        let mut buf = [0xFFFFu16; 4];
        write_wide_null("", &mut buf);
        assert_eq!(buf[0], 0);
    }

    #[test]
    fn write_wide_null_handles_exact_fit_truncation_and_surrogate_pairs() {
        // Exact fit: 3 ASCII chars + NUL in 4-element buffer
        let mut exact = [0xAAAAu16; 4];
        write_wide_null("abc", &mut exact);
        assert_eq!(exact, [b'a' as u16, b'b' as u16, b'c' as u16, 0]);

        // Truncated ASCII in non-zeroed buffer still terminates at last slot
        let mut trunc = [0xBBBBu16; 4];
        write_wide_null("abcdef", &mut trunc);
        assert_eq!(trunc, [b'a' as u16, b'b' as u16, b'c' as u16, 0]);

        // Multi-byte UTF-8 with surrogate pair
        let s = "é😀";
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut wide_buf = [0xCCCCu16; 5];
        write_wide_null(s, &mut wide_buf);
        assert_eq!(&wide_buf[..3], &units[..]);
        assert_eq!(wide_buf[3], 0);

        // Truncated inside surrogate pair still null-terminates cleanly
        let mut tight = [0xDDDDu16; 3];
        write_wide_null(s, &mut tight);
        assert_eq!(tight[0], units[0]);
        assert_eq!(tight[1], units[1]);
        assert_eq!(tight[2], 0);
    }
}
