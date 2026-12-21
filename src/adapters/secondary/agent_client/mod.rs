//! Blocking client for the agent's local socket.
//!
//! Used by the window processes. Plain `std`, no async runtime: run it from a
//! background thread (`cx.background_spawn`) and push results to the UI
//! through a bounded channel.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use thiserror::Error;

use crate::application::ipc::{Envelope, PROTOCOL_VERSION, Request, Response, code, encode_line};

/// Default read and write timeout for requests.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest reply line accepted; a snapshot is far smaller.
const MAX_REPLY_BYTES: usize = 1 << 20;

/// Why a client call failed.
#[derive(Debug, Error)]
pub enum ClientError {
    /// Socket I/O failed.
    #[error("agent socket: {0}")]
    Io(#[from] io::Error),
    /// A line could not be encoded or decoded.
    #[error("bad message: {0}")]
    Json(#[from] serde_json::Error),
    /// Nothing arrived in time. The connection is still usable.
    #[error("timed out waiting for the agent")]
    TimedOut,
    /// The agent closed the connection.
    #[error("agent closed the connection")]
    Closed,
    /// A reply line was over the size limit.
    #[error("reply line too long")]
    TooLong,
    /// The reply did not fit the request (version or id mismatch).
    #[error("protocol error: {0}")]
    Protocol(String),
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Reads reply lines, keeping a partial line across timeouts.
#[derive(Debug)]
struct LineReader {
    reader: BufReader<UnixStream>,
    buf: Vec<u8>,
}

impl LineReader {
    fn next(&mut self) -> Result<Envelope<Response>, ClientError> {
        loop {
            let chunk = match self.reader.fill_buf() {
                Ok(chunk) => chunk,
                Err(e) if is_timeout(&e) => return Err(ClientError::TimedOut),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if chunk.is_empty() {
                return Err(ClientError::Closed);
            }
            let newline = chunk.iter().position(|b| *b == b'\n');
            let take = newline.unwrap_or(chunk.len());
            if self.buf.len().saturating_add(take) > MAX_REPLY_BYTES {
                return Err(ClientError::TooLong);
            }
            self.buf
                .extend_from_slice(chunk.get(..take).unwrap_or_default());
            self.reader.consume(take + usize::from(newline.is_some()));
            if newline.is_some() {
                let parsed = serde_json::from_slice(&self.buf);
                self.buf.clear();
                self.buf.shrink_to(4096);
                return Ok(parsed?);
            }
        }
    }
}

/// A connection to the agent.
#[derive(Debug)]
pub struct AgentClient {
    writer: UnixStream,
    reader: LineReader,
    next_id: u64,
    out: Vec<u8>,
}

impl AgentClient {
    /// Connect to the agent socket with [`DEFAULT_TIMEOUT`] on reads and writes.
    ///
    /// # Errors
    /// Fails when the socket is missing or refuses the connection.
    pub fn connect(path: &Path) -> Result<Self, ClientError> {
        Self::connect_with_timeout(path, DEFAULT_TIMEOUT)
    }

    /// Connect to the agent socket with `timeout` on reads and writes, for
    /// requests that legitimately take longer than a snapshot (a blocklist
    /// refresh downloads a list).
    ///
    /// # Errors
    /// Fails when the socket is missing or refuses the connection.
    pub fn connect_with_timeout(path: &Path, timeout: Duration) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let reader = LineReader {
            reader: BufReader::new(stream.try_clone()?),
            buf: Vec::new(),
        };
        Ok(Self {
            writer: stream,
            reader,
            next_id: 1,
            out: Vec::new(),
        })
    }

    /// Send `request` under a fresh id and wait for its reply.
    ///
    /// # Errors
    /// Fails on I/O errors, a timeout, or a reply that is not for this request.
    pub fn request(&mut self, request: &Request) -> Result<Response, ClientError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.request_with_id(id, request)
    }

    /// Send `request` under an explicit id. Repeating an id with the same
    /// request on one connection returns the first answer without running the
    /// command again, which makes retrying after a timeout safe.
    ///
    /// # Errors
    /// Same as [`AgentClient::request`].
    pub fn request_with_id(&mut self, id: u64, request: &Request) -> Result<Response, ClientError> {
        encode_line(&Envelope::new(id, request), &mut self.out)?;
        self.writer.write_all(&self.out)?;
        self.writer.flush()?;
        let reply = self.reader.next()?;
        check_reply(id, &reply)?;
        Ok(reply.body)
    }

    /// Ask for live events. On success the connection becomes an
    /// [`EventStream`]. `poll` is how long a read may block before the stream
    /// yields [`ClientError::TimedOut`] (it stays usable); `None` blocks
    /// until an event or the end.
    ///
    /// # Errors
    /// Fails when the agent refuses (`busy`, ...) or on I/O errors.
    pub fn subscribe(mut self, poll: Option<Duration>) -> Result<EventStream, ClientError> {
        match self.request(&Request::subscribe_events())? {
            Response::Ok => {}
            Response::Error { code, message } => {
                return Err(ClientError::Protocol(format!("{code}: {message}")));
            }
            other => {
                return Err(ClientError::Protocol(format!("unexpected reply {other:?}")));
            }
        }
        self.writer.set_read_timeout(poll)?;
        Ok(EventStream {
            reader: self.reader,
            done: false,
        })
    }
}

fn check_reply(id: u64, reply: &Envelope<Response>) -> Result<(), ClientError> {
    if reply.v != PROTOCOL_VERSION {
        return Err(ClientError::Protocol(format!(
            "agent speaks version {}",
            reply.v
        )));
    }
    // A too-large or version error carries id 0 because the agent never saw ours.
    let unaddressed = matches!(&reply.body, Response::Error { code: c, .. } if c == code::MALFORMED || c == code::TOO_LARGE);
    if reply.id != id && !unaddressed {
        return Err(ClientError::Protocol(format!(
            "reply id {} for request {id}",
            reply.id
        )));
    }
    Ok(())
}

/// Live replies after a successful [`AgentClient::subscribe`]: events, then
/// possibly `Resync`, then the end. An iterator, meant for a background thread.
#[derive(Debug)]
pub struct EventStream {
    reader: LineReader,
    done: bool,
}

impl Iterator for EventStream {
    type Item = Result<Response, ClientError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.reader.next() {
            Ok(envelope) => Some(Ok(envelope.body)),
            Err(ClientError::TimedOut) => Some(Err(ClientError::TimedOut)),
            Err(ClientError::Closed) => {
                self.done = true;
                None
            }
            Err(other) => {
                self.done = true;
                Some(Err(other))
            }
        }
    }
}
