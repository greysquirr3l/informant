//! The HPACK Huffman code (RFC 7541 section 5.2 and Appendix B), only as much
//! as repairing one header value needs.

/// Longest code in the table, in bits.
const MAX_CODE_BITS: u8 = 30;

/// Decode a Huffman-coded HPACK string. `None` if the bits are not a valid
/// sequence of codes followed by under 8 bits of all-ones padding.
pub(super) fn decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len().saturating_mul(8) / 5);
    let mut code: u32 = 0;
    let mut bits: u8 = 0;
    for &byte in input {
        for shift in (0..8).rev() {
            code = (code << 1) | u32::from((byte >> shift) & 1);
            bits += 1;
            if bits > MAX_CODE_BITS {
                return None;
            }
            if let Some(symbol) = symbol_for(code, bits) {
                out.push(symbol);
                code = 0;
                bits = 0;
            }
        }
    }
    (bits < 8 && code == (1 << bits) - 1).then_some(out)
}

/// Huffman-code `input`, padded with ones to a whole byte.
pub(super) fn encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut acc: u64 = 0;
    let mut bits: u32 = 0;
    for &byte in input {
        let Some(&(code, len)) = CODES.get(usize::from(byte)) else {
            continue;
        };
        acc = (acc << len) | u64::from(code);
        bits += u32::from(len);
        while bits >= 8 {
            bits -= 8;
            out.push(low_byte(acc >> bits));
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        let pad = 8 - bits;
        out.push(low_byte((acc << pad) | ((1 << pad) - 1)));
    }
    out
}

fn low_byte(value: u64) -> u8 {
    u8::try_from(value & 0xff).unwrap_or(u8::MAX)
}

// A linear scan is fine: this runs over one authority literal per connection.
fn symbol_for(code: u32, bits: u8) -> Option<u8> {
    CODES
        .iter()
        .position(|&(c, len)| len == bits && c == code)
        .and_then(|index| u8::try_from(index).ok())
}

/// `(code, bit length)` for every byte value, from RFC 7541 Appendix B.
const CODES: [(u32, u8); 256] = [
    (0x1ff8, 13),
    (0x7f_ffd8, 23),
    (0xfff_ffe2, 28),
    (0xfff_ffe3, 28),
    (0xfff_ffe4, 28),
    (0xfff_ffe5, 28),
    (0xfff_ffe6, 28),
    (0xfff_ffe7, 28),
    (0xfff_ffe8, 28),
    (0xff_ffea, 24),
    (0x3fff_fffc, 30),
    (0xfff_ffe9, 28),
    (0xfff_ffea, 28),
    (0x3fff_fffd, 30),
    (0xfff_ffeb, 28),
    (0xfff_ffec, 28),
    (0xfff_ffed, 28),
    (0xfff_ffee, 28),
    (0xfff_ffef, 28),
    (0xfff_fff0, 28),
    (0xfff_fff1, 28),
    (0xfff_fff2, 28),
    (0x3fff_fffe, 30),
    (0xfff_fff3, 28),
    (0xfff_fff4, 28),
    (0xfff_fff5, 28),
    (0xfff_fff6, 28),
    (0xfff_fff7, 28),
    (0xfff_fff8, 28),
    (0xfff_fff9, 28),
    (0xfff_fffa, 28),
    (0xfff_fffb, 28),
    (0x14, 6),
    (0x3f8, 10),
    (0x3f9, 10),
    (0xffa, 12),
    (0x1ff9, 13),
    (0x15, 6),
    (0xf8, 8),
    (0x7fa, 11),
    (0x3fa, 10),
    (0x3fb, 10),
    (0xf9, 8),
    (0x7fb, 11),
    (0xfa, 8),
    (0x16, 6),
    (0x17, 6),
    (0x18, 6),
    (0x0, 5),
    (0x1, 5),
    (0x2, 5),
    (0x19, 6),
    (0x1a, 6),
    (0x1b, 6),
    (0x1c, 6),
    (0x1d, 6),
    (0x1e, 6),
    (0x1f, 6),
    (0x5c, 7),
    (0xfb, 8),
    (0x7ffc, 15),
    (0x20, 6),
    (0xffb, 12),
    (0x3fc, 10),
    (0x1ffa, 13),
    (0x21, 6),
    (0x5d, 7),
    (0x5e, 7),
    (0x5f, 7),
    (0x60, 7),
    (0x61, 7),
    (0x62, 7),
    (0x63, 7),
    (0x64, 7),
    (0x65, 7),
    (0x66, 7),
    (0x67, 7),
    (0x68, 7),
    (0x69, 7),
    (0x6a, 7),
    (0x6b, 7),
    (0x6c, 7),
    (0x6d, 7),
    (0x6e, 7),
    (0x6f, 7),
    (0x70, 7),
    (0x71, 7),
    (0x72, 7),
    (0xfc, 8),
    (0x73, 7),
    (0xfd, 8),
    (0x1ffb, 13),
    (0x7_fff0, 19),
    (0x1ffc, 13),
    (0x3ffc, 14),
    (0x22, 6),
    (0x7ffd, 15),
    (0x3, 5),
    (0x23, 6),
    (0x4, 5),
    (0x24, 6),
    (0x5, 5),
    (0x25, 6),
    (0x26, 6),
    (0x27, 6),
    (0x6, 5),
    (0x74, 7),
    (0x75, 7),
    (0x28, 6),
    (0x29, 6),
    (0x2a, 6),
    (0x7, 5),
    (0x2b, 6),
    (0x76, 7),
    (0x2c, 6),
    (0x8, 5),
    (0x9, 5),
    (0x2d, 6),
    (0x77, 7),
    (0x78, 7),
    (0x79, 7),
    (0x7a, 7),
    (0x7b, 7),
    (0x7ffe, 15),
    (0x7fc, 11),
    (0x3ffd, 14),
    (0x1ffd, 13),
    (0xfff_fffc, 28),
    (0xf_ffe6, 20),
    (0x3f_ffd2, 22),
    (0xf_ffe7, 20),
    (0xf_ffe8, 20),
    (0x3f_ffd3, 22),
    (0x3f_ffd4, 22),
    (0x3f_ffd5, 22),
    (0x7f_ffd9, 23),
    (0x3f_ffd6, 22),
    (0x7f_ffda, 23),
    (0x7f_ffdb, 23),
    (0x7f_ffdc, 23),
    (0x7f_ffdd, 23),
    (0x7f_ffde, 23),
    (0xff_ffeb, 24),
    (0x7f_ffdf, 23),
    (0xff_ffec, 24),
    (0xff_ffed, 24),
    (0x3f_ffd7, 22),
    (0x7f_ffe0, 23),
    (0xff_ffee, 24),
    (0x7f_ffe1, 23),
    (0x7f_ffe2, 23),
    (0x7f_ffe3, 23),
    (0x7f_ffe4, 23),
    (0x1f_ffdc, 21),
    (0x3f_ffd8, 22),
    (0x7f_ffe5, 23),
    (0x3f_ffd9, 22),
    (0x7f_ffe6, 23),
    (0x7f_ffe7, 23),
    (0xff_ffef, 24),
    (0x3f_ffda, 22),
    (0x1f_ffdd, 21),
    (0xf_ffe9, 20),
    (0x3f_ffdb, 22),
    (0x3f_ffdc, 22),
    (0x7f_ffe8, 23),
    (0x7f_ffe9, 23),
    (0x1f_ffde, 21),
    (0x7f_ffea, 23),
    (0x3f_ffdd, 22),
    (0x3f_ffde, 22),
    (0xff_fff0, 24),
    (0x1f_ffdf, 21),
    (0x3f_ffdf, 22),
    (0x7f_ffeb, 23),
    (0x7f_ffec, 23),
    (0x1f_ffe0, 21),
    (0x1f_ffe1, 21),
    (0x3f_ffe0, 22),
    (0x1f_ffe2, 21),
    (0x7f_ffed, 23),
    (0x3f_ffe1, 22),
    (0x7f_ffee, 23),
    (0x7f_ffef, 23),
    (0xf_ffea, 20),
    (0x3f_ffe2, 22),
    (0x3f_ffe3, 22),
    (0x3f_ffe4, 22),
    (0x7f_fff0, 23),
    (0x3f_ffe5, 22),
    (0x3f_ffe6, 22),
    (0x7f_fff1, 23),
    (0x3ff_ffe0, 26),
    (0x3ff_ffe1, 26),
    (0xf_ffeb, 20),
    (0x7_fff1, 19),
    (0x3f_ffe7, 22),
    (0x7f_fff2, 23),
    (0x3f_ffe8, 22),
    (0x1ff_ffec, 25),
    (0x3ff_ffe2, 26),
    (0x3ff_ffe3, 26),
    (0x3ff_ffe4, 26),
    (0x7ff_ffde, 27),
    (0x7ff_ffdf, 27),
    (0x3ff_ffe5, 26),
    (0xff_fff1, 24),
    (0x1ff_ffed, 25),
    (0x7_fff2, 19),
    (0x1f_ffe3, 21),
    (0x3ff_ffe6, 26),
    (0x7ff_ffe0, 27),
    (0x7ff_ffe1, 27),
    (0x3ff_ffe7, 26),
    (0x7ff_ffe2, 27),
    (0xff_fff2, 24),
    (0x1f_ffe4, 21),
    (0x1f_ffe5, 21),
    (0x3ff_ffe8, 26),
    (0x3ff_ffe9, 26),
    (0xfff_fffd, 28),
    (0x7ff_ffe3, 27),
    (0x7ff_ffe4, 27),
    (0x7ff_ffe5, 27),
    (0xf_ffec, 20),
    (0xff_fff3, 24),
    (0xf_ffed, 20),
    (0x1f_ffe6, 21),
    (0x3f_ffe9, 22),
    (0x1f_ffe7, 21),
    (0x1f_ffe8, 21),
    (0x7f_fff3, 23),
    (0x3f_ffea, 22),
    (0x3f_ffeb, 22),
    (0x1ff_ffee, 25),
    (0x1ff_ffef, 25),
    (0xff_fff4, 24),
    (0xff_fff5, 24),
    (0x3ff_ffea, 26),
    (0x7f_fff4, 23),
    (0x3ff_ffeb, 26),
    (0x7ff_ffe6, 27),
    (0x3ff_ffec, 26),
    (0x3ff_ffed, 26),
    (0x7ff_ffe7, 27),
    (0x7ff_ffe8, 27),
    (0x7ff_ffe9, 27),
    (0x7ff_ffea, 27),
    (0x7ff_ffeb, 27),
    (0xfff_fffe, 28),
    (0x7ff_ffec, 27),
    (0x7ff_ffed, 27),
    (0x7ff_ffee, 27),
    (0x7ff_ffef, 27),
    (0x7ff_fff0, 27),
    (0x3ff_ffee, 26),
];
