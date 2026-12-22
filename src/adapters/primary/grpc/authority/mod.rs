//! Repairs the `:authority` header opensnitchd's gRPC client sends over a unix
//! socket, before h2 sees it.
//!
//! opensnitchd 1.7.2 bundles grpc-go 1.32, which dials the bare socket path
//! and sends `///tmp/osui.sock` as `:authority`. h2 rejects that as a
//! malformed authority and resets every stream with `PROTOCOL_ERROR` before
//! tonic runs, so the daemon never gets past `Ping`. h2 has no switch to relax
//! the check and the daemon is never modified, so this wrapper rewrites the
//! value on the way in. tonic ignores the authority.
//!
//! Invariant: the rewrite (`/` to `_`, both 6-bit Huffman codes) keeps every
//! string, frame and HPACK dynamic-table entry the same size. That is what
//! lets this work without tracking the dynamic table: h2's decoder stores the
//! repaired value, and grpc-go's later indexed references resolve to it.

mod frames;
mod hpack;
mod huffman;
#[cfg(test)]
pub(super) mod tests;

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tonic::transport::server::Connected;

use frames::Scanner;

/// Bytes read from the socket per scan step.
const READ_CHUNK: usize = 8 * 1024;

/// A client stream whose incoming header blocks get their `:authority`
/// repaired. Writes pass straight through.
#[derive(Debug)]
pub(super) struct AuthorityRepair<S> {
    inner: S,
    scanner: Scanner,
    /// Scanned bytes not yet handed to the reader. Holds at most one read
    /// chunk plus one header block; emptied as the reader takes them.
    ready: Vec<u8>,
    ready_pos: usize,
    eof: bool,
}

impl<S> AuthorityRepair<S> {
    /// Wrap a freshly accepted client stream.
    pub(super) fn new(inner: S) -> Self {
        Self {
            inner,
            scanner: Scanner::default(),
            ready: Vec::new(),
            ready_pos: 0,
            eof: false,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for AuthorityRepair<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if let Some(pending) = this.ready.get(this.ready_pos..)
                && !pending.is_empty()
            {
                let n = pending.len().min(buf.remaining());
                buf.put_slice(pending.get(..n).unwrap_or_default());
                this.ready_pos += n;
                if this.ready_pos >= this.ready.len() {
                    this.ready.clear();
                    this.ready_pos = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if this.eof {
                return Poll::Ready(Ok(()));
            }
            if this.scanner.is_passthrough() {
                return Pin::new(&mut this.inner).poll_read(cx, buf);
            }
            let mut chunk = [0_u8; READ_CHUNK];
            let mut chunk_buf = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut chunk_buf))?;
            let filled = chunk_buf.filled();
            if filled.is_empty() {
                this.scanner.finish(&mut this.ready);
                this.eof = true;
            } else {
                this.scanner.push(filled, &mut this.ready);
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for AuthorityRepair<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

impl<S: Connected> Connected for AuthorityRepair<S> {
    type ConnectInfo = S::ConnectInfo;

    fn connect_info(&self) -> Self::ConnectInfo {
        self.inner.connect_info()
    }
}
