//! 无依赖 base64 编码（RFC 4648 标准字母表，带 `=` 填充）。

/// 把字节编码为 base64 字符串。
pub(crate) fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// 把 base64 字符串解码回字节；遇到非法字符返回 `None`。
///
/// 只接受标准字母表与 `=` 填充，空白字符直接忽略（线格式里偶有换行）。
/// 用途单一：落档时把内联图片还原成原始字节写文件——档案里存的是图，不是图的编码。
pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(ch: u8) -> Option<u32> {
        match ch {
            b'A'..=b'Z' => Some((ch - b'A') as u32),
            b'a'..=b'z' => Some((ch - b'a') as u32 + 26),
            b'0'..=b'9' => Some((ch - b'0') as u32 + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for ch in text.bytes() {
        match ch {
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => {
                acc = (acc << 6) | value(ch)?;
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    out.push((acc >> bits) as u8);
                    acc &= (1 << bits) - 1;
                }
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decode_roundtrips_encode() {
        for raw in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foobar",
            &[0x89, b'P', b'N', b'G'],
        ] {
            let encoded = base64_encode(raw);
            assert_eq!(
                base64_decode(&encoded).unwrap(),
                raw,
                "往返必须一致: {encoded}"
            );
        }
        assert!(base64_decode("!!!!").is_none(), "非法字符要返回 None");
    }

    #[test]
    fn base64_encode_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(
            base64_encode(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']),
            "iVBORw0KGgo="
        );
    }
}
