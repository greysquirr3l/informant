//! A forward-only reader of the client half of an HTTP/2 connection
//! (RFC 9113 sections 3.4 and 4.1). Bytes pass through unchanged, except that
//! each header block is held until it is complete and then repaired.

use std::ops::Range;

use super::hpack;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const FRAME_HEADER_LEN: usize = 9;
const TYPE_HEADERS: u8 = 0x1;
const TYPE_CONTINUATION: u8 = 0x9;
const FLAG_END_HEADERS: u8 = 0x4;
const FLAG_PADDED: u8 = 0x8;
const FLAG_PRIORITY: u8 = 0x20;
const PRIORITY_LEN: usize = 5;

/// Largest header block held for repair. gRPC request headers are a few
/// hundred bytes; past this the block goes through untouched and the scanner
/// stops reading the connection.
pub(super) const MAX_HELD_BLOCK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Preface { matched: usize },
    FrameHeader { got: usize },
    Skip { left: usize },
    HeaderPayload { left: usize },
    Passthrough,
}

/// Scans one connection. What removes held bytes: the end of their header
/// block, a frame that breaks the block, the size cap, or end of stream.
#[derive(Debug)]
pub(super) struct Scanner {
    state: State,
    header: [u8; FRAME_HEADER_LEN],
    /// Raw frames of the header block being collected, frame headers included.
    held: Vec<u8>,
    /// Where each held frame's header-block fragment sits in `held`.
    fragments: Vec<Range<usize>>,
    payload_start: usize,
    frame_type: u8,
    frame_flags: u8,
}

impl Default for Scanner {
    fn default() -> Self {
        Self {
            state: State::Preface { matched: 0 },
            header: [0; FRAME_HEADER_LEN],
            held: Vec::new(),
            fragments: Vec::new(),
            payload_start: 0,
            frame_type: 0,
            frame_flags: 0,
        }
    }
}

impl Scanner {
    /// True once the scanner has stopped looking at the connection; every
    /// later byte would pass through unchanged.
    pub(super) fn is_passthrough(&self) -> bool {
        self.state == State::Passthrough && self.held.is_empty()
    }

    /// Feed bytes read from the client; append the bytes now safe to hand to
    /// h2 to `out`.
    pub(super) fn push(&mut self, mut input: &[u8], out: &mut Vec<u8>) {
        while !input.is_empty() {
            let consumed = self.step(input, out);
            if consumed == 0 {
                // Every state consumes at least one byte; never spin.
                self.give_up(out);
                out.extend_from_slice(input);
                return;
            }
            input = input.get(consumed..).unwrap_or_default();
        }
    }

    /// The client closed its half: release whatever is held, as it is.
    pub(super) fn finish(&mut self, out: &mut Vec<u8>) {
        self.give_up(out);
    }

    fn step(&mut self, input: &[u8], out: &mut Vec<u8>) -> usize {
        match self.state {
            State::Passthrough => {
                out.extend_from_slice(input);
                input.len()
            }
            State::Preface { matched } => {
                let want = PREFACE.get(matched..).unwrap_or_default();
                let n = want.len().min(input.len());
                let head = input.get(..n).unwrap_or_default();
                out.extend_from_slice(head);
                self.state = if want.get(..n) != Some(head) {
                    State::Passthrough
                } else if n == want.len() {
                    State::FrameHeader { got: 0 }
                } else {
                    State::Preface {
                        matched: matched + n,
                    }
                };
                n
            }
            State::FrameHeader { got } => {
                let n = (FRAME_HEADER_LEN - got).min(input.len());
                if let (Some(dst), Some(src)) = (self.header.get_mut(got..got + n), input.get(..n))
                {
                    dst.copy_from_slice(src);
                }
                if got + n == FRAME_HEADER_LEN {
                    self.on_frame_header(out);
                } else {
                    self.state = State::FrameHeader { got: got + n };
                }
                n
            }
            State::Skip { left } => {
                let n = left.min(input.len());
                out.extend_from_slice(input.get(..n).unwrap_or_default());
                self.state = if n == left {
                    State::FrameHeader { got: 0 }
                } else {
                    State::Skip { left: left - n }
                };
                n
            }
            State::HeaderPayload { left } => {
                let n = left.min(input.len());
                self.held
                    .extend_from_slice(input.get(..n).unwrap_or_default());
                if n == left {
                    self.on_header_payload(out);
                } else {
                    self.state = State::HeaderPayload { left: left - n };
                }
                n
            }
        }
    }

    fn on_frame_header(&mut self, out: &mut Vec<u8>) {
        let [l0, l1, l2, frame_type, flags, ..] = self.header;
        let len = usize::from(l0) << 16 | usize::from(l1) << 8 | usize::from(l2);
        if !self.held.is_empty() && frame_type != TYPE_CONTINUATION {
            // The block was broken off; h2 rejects that, so hand it over as is.
            self.release_held(out);
        }
        let collecting = if self.held.is_empty() {
            frame_type == TYPE_HEADERS
        } else {
            frame_type == TYPE_CONTINUATION
        };
        if !collecting {
            out.extend_from_slice(&self.header);
            self.state = if len == 0 {
                State::FrameHeader { got: 0 }
            } else {
                State::Skip { left: len }
            };
            return;
        }
        if self.held.len() + FRAME_HEADER_LEN + len > MAX_HELD_BLOCK {
            self.release_held(out);
            out.extend_from_slice(&self.header);
            self.state = State::Passthrough;
            return;
        }
        self.held.extend_from_slice(&self.header);
        self.payload_start = self.held.len();
        self.frame_type = frame_type;
        self.frame_flags = flags;
        if len == 0 {
            self.on_header_payload(out);
        } else {
            self.state = State::HeaderPayload { left: len };
        }
    }

    fn on_header_payload(&mut self, out: &mut Vec<u8>) {
        self.state = State::FrameHeader { got: 0 };
        let payload = self.payload_start..self.held.len();
        let Some(fragment) = self.fragment(payload) else {
            // Bad padding: h2 rejects the frame, so hand it over as is.
            self.release_held(out);
            return;
        };
        self.fragments.push(fragment);
        if self.frame_flags & FLAG_END_HEADERS != 0 {
            self.repair_held();
            self.release_held(out);
        }
    }

    /// The header-block fragment inside a frame payload, without the pad
    /// length, priority fields and padding a HEADERS frame may carry.
    fn fragment(&self, payload: Range<usize>) -> Option<Range<usize>> {
        if self.frame_type != TYPE_HEADERS {
            return Some(payload);
        }
        let mut start = payload.start;
        let mut pad = 0;
        if self.frame_flags & FLAG_PADDED != 0 {
            pad = usize::from(*self.held.get(start)?);
            start += 1;
        }
        if self.frame_flags & FLAG_PRIORITY != 0 {
            start += PRIORITY_LEN;
        }
        let end = payload.end.checked_sub(pad)?;
        (start <= end).then_some(start..end)
    }

    fn repair_held(&mut self) {
        let mut block = Vec::new();
        for range in &self.fragments {
            block.extend_from_slice(self.held.get(range.clone()).unwrap_or_default());
        }
        if !hpack::repair_block(&mut block) {
            return;
        }
        // The repair keeps the block's length, so it maps back fragment by
        // fragment.
        let mut repaired = block.as_slice();
        for range in &self.fragments {
            let Some((head, rest)) = repaired.split_at_checked(range.len()) else {
                return;
            };
            if let Some(dst) = self.held.get_mut(range.clone()) {
                dst.copy_from_slice(head);
            }
            repaired = rest;
        }
    }

    fn release_held(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.held);
        self.fragments.clear();
    }

    fn give_up(&mut self, out: &mut Vec<u8>) {
        self.release_held(out);
        self.state = State::Passthrough;
    }
}
