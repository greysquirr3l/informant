//! Reading and writing one JSON line at a time with hard limits.

use std::io;
use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::application::ipc::{Envelope, encode_line};

/// What [`read_line`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Frame {
    /// A complete line is in the buffer (newline stripped).
    Line,
    /// The peer closed the stream between lines.
    Eof,
    /// The line passed the limit; the stream is not usable any more.
    TooLong,
}

/// Read up to the next newline into `buf`, never holding more than `max`
/// bytes. `buf` is not cleared: the caller clears it after using a line, which
/// also makes this safe to cancel mid-line (partial bytes stay in `buf`).
/// Once a line has started, each further chunk must arrive within
/// `partial_timeout`.
pub(super) async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
    partial_timeout: Duration,
) -> io::Result<Frame> {
    loop {
        let chunk = if buf.is_empty() {
            reader.fill_buf().await?
        } else {
            tokio::time::timeout(partial_timeout, reader.fill_buf())
                .await
                .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??
        };
        if chunk.is_empty() {
            return Ok(if buf.is_empty() {
                Frame::Eof
            } else {
                Frame::Line
            });
        }
        let newline = chunk.iter().position(|b| *b == b'\n');
        let take = newline.unwrap_or(chunk.len());
        if buf.len().saturating_add(take) > max {
            return Ok(Frame::TooLong);
        }
        buf.extend_from_slice(chunk.get(..take).unwrap_or_default());
        reader.consume(take + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Frame::Line);
        }
    }
}

/// Serialise `envelope` into the reused `scratch` and write it as one line.
pub(super) async fn write_line<W: AsyncWrite + Unpin + Send, T: Serialize + Send + Sync>(
    writer: &mut W,
    envelope: &Envelope<T>,
    scratch: &mut Vec<u8>,
    timeout: Duration,
) -> io::Result<()> {
    encode_line(envelope, scratch).map_err(io::Error::other)?;
    tokio::time::timeout(timeout, async {
        writer.write_all(scratch).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}
