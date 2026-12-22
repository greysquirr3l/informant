//! Tests against header blocks captured from opensnitchd 1.7.2 (grpc-go
//! 1.32.0) dialing `unix:///tmp/osui.sock`.

use std::error::Error;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::frames::{MAX_HELD_BLOCK, Scanner};
use super::{AuthorityRepair, hpack, huffman};

type R = Result<(), Box<dyn Error>>;

/// The daemon's first `Ping`: `:authority` is `///tmp/osui.sock`, Huffman
/// coded and added to the dynamic table.
pub(in crate::adapters::primary::grpc) const DAEMON_PING_BLOCK: &str = concat!(
    "8386458d62bb0e9390f42fc3231acd54df418c6186134d6c1d1699741c9d7f5f8b1d75d062",
    "0d263d4c4d65647a8a9acac8b4c7602bb225c140027465864d833505b11f40899acac8b24d",
    "494f6a7f857df7de086d",
);
/// The daemon's `Subscribe` right after: the authority is a dynamic-table
/// reference (`indexed 66`).
const DAEMON_SUBSCRIBE_BLOCK: &str =
    "8386459062bb0e9390f42fc3231bad8d04b0d197c3c2c1c07f00867df7de7db7ed";
/// Where the authority value sits in `DAEMON_PING_BLOCK`.
const AUTHORITY_VALUE: std::ops::Range<usize> = 19..31;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

pub(in crate::adapters::primary::grpc) fn hex(s: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let digits = s.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return Err("odd hex length".into());
    }
    digits
        .chunks(2)
        .map(|pair| Ok(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?))
        .collect()
}

pub(in crate::adapters::primary::grpc) fn frame(
    frame_type: u8,
    flags: u8,
    stream: u32,
    payload: &[u8],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let len = u32::try_from(payload.len())?.to_be_bytes();
    let [_, l0, l1, l2] = len;
    let mut out = vec![l0, l1, l2, frame_type, flags];
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn repaired_ping_block() -> Result<Vec<u8>, Box<dyn Error>> {
    let mut block = hex(DAEMON_PING_BLOCK)?;
    if !hpack::repair_block(&mut block) {
        return Err("ping block not repaired".into());
    }
    Ok(block)
}

/// The start of the daemon's connection, and the same bytes as h2 should see
/// them.
fn daemon_stream() -> Result<(Vec<u8>, Vec<u8>), Box<dyn Error>> {
    let data = frame(0x0, 0x1, 3, &[0, 0, 0, 0, 0])?;
    let settings = frame(0x4, 0x0, 0, &[])?;
    let build = |ping: &[u8]| -> Result<Vec<u8>, Box<dyn Error>> {
        let mut out = PREFACE.to_vec();
        out.extend(&settings);
        out.extend(frame(0x1, 0x4, 1, ping)?);
        out.extend(frame(0x1, 0x4, 3, &hex(DAEMON_SUBSCRIBE_BLOCK)?)?);
        out.extend(&data);
        Ok(out)
    };
    Ok((
        build(&hex(DAEMON_PING_BLOCK)?)?,
        build(&repaired_ping_block()?)?,
    ))
}

fn scan_in_chunks(input: &[u8], split: usize) -> Vec<u8> {
    let mut scanner = Scanner::default();
    let mut out = Vec::new();
    let (head, tail) = input.split_at_checked(split).unwrap_or((input, &[]));
    scanner.push(head, &mut out);
    scanner.push(tail, &mut out);
    scanner.finish(&mut out);
    out
}

#[test]
fn huffman_decodes_the_captured_authority_and_round_trips() -> R {
    let coded = hex("6186134d6c1d1699741c9d7f")?;
    let decoded = huffman::decode(&coded).ok_or("valid huffman")?;
    assert_eq!(decoded, b"///tmp/osui.sock");
    assert_eq!(huffman::encode(&decoded), coded);
    Ok(())
}

#[test]
fn huffman_round_trips_every_byte_value() -> R {
    let all: Vec<u8> = (0..=u8::MAX).collect();
    let decoded = huffman::decode(&huffman::encode(&all)).ok_or("valid huffman")?;
    assert_eq!(decoded, all);
    Ok(())
}

#[test]
fn huffman_rejects_padding_that_is_not_all_ones() {
    // '0' is the 5-bit code 00000; three zero bits of padding are invalid.
    assert_eq!(huffman::decode(&[0x00]), None);
}

#[test]
fn only_invalid_authorities_with_a_slash_are_repaired() {
    assert_eq!(
        hpack::repaired_authority(b"///tmp/osui.sock").as_deref(),
        Some(&b"___tmp_osui.sock"[..])
    );
    assert_eq!(hpack::repaired_authority(b"localhost"), None);
    assert_eq!(hpack::repaired_authority(b"localhost:50051"), None);
    assert_eq!(hpack::repaired_authority(b"bad host"), None);
    assert_eq!(hpack::repaired_authority(b"/bad host"), None);
}

#[test]
fn the_daemon_ping_block_gets_a_valid_authority_and_nothing_else_moves() -> R {
    let original = hex(DAEMON_PING_BLOCK)?;
    let repaired = repaired_ping_block()?;
    assert_eq!(repaired.len(), original.len());
    let value = repaired.get(AUTHORITY_VALUE).ok_or("authority in range")?;
    assert_eq!(
        huffman::decode(value).ok_or("valid huffman")?,
        b"___tmp_osui.sock"
    );
    assert_eq!(
        repaired.get(..AUTHORITY_VALUE.start),
        original.get(..AUTHORITY_VALUE.start)
    );
    assert_eq!(
        repaired.get(AUTHORITY_VALUE.end..),
        original.get(AUTHORITY_VALUE.end..)
    );
    Ok(())
}

#[test]
fn a_block_that_only_references_the_authority_is_left_alone() -> R {
    let mut block = hex(DAEMON_SUBSCRIBE_BLOCK)?;
    assert!(!hpack::repair_block(&mut block));
    assert_eq!(block, hex(DAEMON_SUBSCRIBE_BLOCK)?);
    Ok(())
}

#[test]
fn a_raw_literal_with_a_literal_name_is_repaired() {
    let mut block = vec![0x00, 10];
    block.extend_from_slice(b":authority");
    block.push(16);
    block.extend_from_slice(b"///tmp/osui.sock");
    assert!(hpack::repair_block(&mut block));
    assert!(block.ends_with(b"___tmp_osui.sock"));
}

#[test]
fn a_truncated_block_is_left_alone() -> R {
    let original = hex(DAEMON_PING_BLOCK)?;
    let mut block = original.get(..25).ok_or("prefix")?.to_vec();
    assert!(!hpack::repair_block(&mut block));
    assert_eq!(Some(block.as_slice()), original.get(..25));
    Ok(())
}

#[test]
fn the_scanner_repairs_the_daemon_stream_at_every_split_point() -> R {
    let (input, expected) = daemon_stream()?;
    assert_ne!(input, expected);
    for split in 0..=input.len() {
        assert_eq!(scan_in_chunks(&input, split), expected, "split at {split}");
    }
    Ok(())
}

#[test]
fn an_authority_split_across_padded_headers_and_continuation_is_repaired() -> R {
    let build = |block: &[u8]| -> Result<Vec<u8>, Box<dyn Error>> {
        let (first, rest) = block.split_at_checked(25).ok_or("split")?;
        // PADDED (3 bytes) + PRIORITY, no END_HEADERS.
        let mut headers = vec![3, 0, 0, 0, 0, 16];
        headers.extend_from_slice(first);
        headers.extend_from_slice(&[0, 0, 0]);
        let mut out = PREFACE.to_vec();
        out.extend(frame(0x1, 0x8 | 0x20, 1, &headers)?);
        out.extend(frame(0x9, 0x4, 1, rest)?);
        Ok(out)
    };
    let input = build(&hex(DAEMON_PING_BLOCK)?)?;
    let expected = build(&repaired_ping_block()?)?;
    for split in 0..=input.len() {
        assert_eq!(scan_in_chunks(&input, split), expected, "split at {split}");
    }
    Ok(())
}

#[test]
fn an_oversized_block_and_a_non_http2_stream_pass_through_untouched() -> R {
    let mut big = hex(DAEMON_PING_BLOCK)?;
    big.resize(MAX_HELD_BLOCK, 0x83);
    let mut oversized = PREFACE.to_vec();
    oversized.extend(frame(0x1, 0x4, 1, &big)?);
    assert_eq!(scan_in_chunks(&oversized, 100), oversized);

    let mut not_h2 = b"GET / HTTP/1.1\r\n\r\n".to_vec();
    not_h2.extend(hex(DAEMON_PING_BLOCK)?);
    assert_eq!(scan_in_chunks(&not_h2, 7), not_h2);
    Ok(())
}

#[tokio::test]
async fn the_wrapper_hands_the_reader_the_repaired_stream() -> R {
    let (input, expected) = daemon_stream()?;
    let (mut client, server) = tokio::io::duplex(16);
    let writer = tokio::spawn(async move {
        client.write_all(&input).await?;
        client.shutdown().await
    });
    let mut read = Vec::new();
    AuthorityRepair::new(server).read_to_end(&mut read).await?;
    writer.await??;
    assert_eq!(read, expected);
    Ok(())
}
