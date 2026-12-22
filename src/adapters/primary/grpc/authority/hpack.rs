//! Finding and repairing `:authority` literals inside one HPACK header block
//! (RFC 7541 section 6), without decoding the rest of the block.

use tonic::codegen::http::uri::Authority;

use super::huffman;

/// `:authority` in the HPACK static table (RFC 7541 Appendix A).
const AUTHORITY_INDEX: u64 = 1;
const AUTHORITY_NAME: &[u8] = b":authority";

/// Rewrite, in place, every literal `:authority` value in `block` that
/// `http` rejects into one it accepts. Returns true if anything changed.
///
/// The walk stops at the first representation it cannot parse and leaves the
/// rest alone; h2 reports the malformed block itself.
pub(super) fn repair_block(block: &mut [u8]) -> bool {
    let mut pos = 0;
    let mut changed = false;
    while let Some(&first) = block.get(pos) {
        let next = if first & 0x80 != 0 {
            // Indexed field. A dynamic entry holding an authority already
            // holds the repaired value, because the literal that added it was
            // repaired on the way in.
            integer(block, pos, 7).map(|(_, end)| end)
        } else if first & 0xe0 == 0x20 {
            // Dynamic table size update.
            integer(block, pos, 5).map(|(_, end)| end)
        } else {
            let prefix = if first & 0x40 != 0 { 6 } else { 4 };
            literal(block, pos, prefix, &mut changed)
        };
        let Some(next) = next else { break };
        pos = next;
    }
    changed
}

/// The authority h2 will accept in place of `value`, or `None` when `value`
/// is already valid or cannot be repaired.
///
/// Every `/` becomes `_`. Both have 6-bit Huffman codes, so the repaired
/// value is exactly as long as the original whether it is sent raw or
/// Huffman-coded.
pub(super) fn repaired_authority(value: &[u8]) -> Option<Vec<u8>> {
    if !value.contains(&b'/') || Authority::try_from(value).is_ok() {
        return None;
    }
    let repaired: Vec<u8> = value
        .iter()
        .map(|&b| if b == b'/' { b'_' } else { b })
        .collect();
    Authority::try_from(repaired.as_slice())
        .is_ok()
        .then_some(repaired)
}

fn literal(block: &mut [u8], pos: usize, prefix: u8, changed: &mut bool) -> Option<usize> {
    let (index, mut pos) = integer(block, pos, prefix)?;
    let is_authority = if index == 0 {
        let name = StringAt::parse(block, pos)?;
        pos = name.end;
        name.decoded(block)?.as_slice() == AUTHORITY_NAME
    } else {
        index == AUTHORITY_INDEX
    };
    let value = StringAt::parse(block, pos)?;
    if is_authority && let Some(slot) = block.get_mut(value.start..value.end) {
        *changed |= repair_value(slot, value.huffman);
    }
    Some(value.end)
}

fn repair_value(slot: &mut [u8], huffman: bool) -> bool {
    let decoded = if huffman {
        let Some(decoded) = huffman::decode(slot) else {
            return false;
        };
        decoded
    } else {
        slot.to_vec()
    };
    let Some(repaired) = repaired_authority(&decoded) else {
        return false;
    };
    let encoded = if huffman {
        huffman::encode(&repaired)
    } else {
        repaired
    };
    if encoded.len() != slot.len() {
        return false;
    }
    slot.copy_from_slice(&encoded);
    true
}

/// Where one HPACK string literal's bytes sit in the block.
struct StringAt {
    start: usize,
    end: usize,
    huffman: bool,
}

impl StringAt {
    fn parse(block: &[u8], pos: usize) -> Option<Self> {
        let huffman = block.get(pos)? & 0x80 != 0;
        let (len, start) = integer(block, pos, 7)?;
        let end = start.checked_add(usize::try_from(len).ok()?)?;
        (end <= block.len()).then_some(Self {
            start,
            end,
            huffman,
        })
    }

    fn decoded(&self, block: &[u8]) -> Option<Vec<u8>> {
        let raw = block.get(self.start..self.end)?;
        if self.huffman {
            huffman::decode(raw)
        } else {
            Some(raw.to_vec())
        }
    }
}

/// An HPACK integer with an N-bit prefix (RFC 7541 section 5.1), and the
/// position just past it.
fn integer(block: &[u8], pos: usize, prefix: u8) -> Option<(u64, usize)> {
    let mask = (1_u8 << prefix) - 1;
    let mut value = u64::from(block.get(pos)? & mask);
    let mut pos = pos.checked_add(1)?;
    if value < u64::from(mask) {
        return Some((value, pos));
    }
    let mut shift = 0_u32;
    loop {
        let byte = *block.get(pos)?;
        pos = pos.checked_add(1)?;
        value = value.checked_add(u64::from(byte & 0x7f) << shift)?;
        if byte & 0x80 == 0 {
            return Some((value, pos));
        }
        shift += 7;
        if shift > 56 {
            return None;
        }
    }
}
