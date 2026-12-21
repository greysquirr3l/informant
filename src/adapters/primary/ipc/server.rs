//! The agent side of the local IPC: accept loop and per-connection tasks.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{BufReader, ReadHalf, WriteHalf, split};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};

use super::framing::{Frame, read_line, write_line};
use super::replay::{Lookup, ReplayCache};
use super::subscribers::{Subscribers, Subscription};
use crate::application::ipc::{
    Envelope, IdOnly, MAX_LINE_BYTES, PROTOCOL_VERSION, Request, Response, code,
};
use crate::application::ipc_commands::{Commands, Dispatcher};
use crate::domain::access::peer_allowed;

/// Connections served at once; more are closed at accept.
pub const MAX_CONNECTIONS: usize = 32;

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const PARTIAL_LINE_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
const SHUTDOWN_REAP: Duration = Duration::from_secs(1);
/// Longest echo of a parse error in a reply.
const ERROR_ECHO_CHARS: usize = 120;
/// Buffer size kept between lines; bigger buffers are released.
const KEEP_BUFFER: usize = 4096;

/// Server settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcConfig {
    /// The only uid whose connections are served.
    pub agent_uid: u32,
    /// Simultaneous connection cap.
    pub max_connections: usize,
}

impl IpcConfig {
    /// Serve the user this process runs as.
    #[must_use]
    pub fn for_current_user() -> Self {
        Self {
            agent_uid: rustix::process::geteuid().as_raw(),
            max_connections: MAX_CONNECTIONS,
        }
    }
}

/// Owns the accept task, which owns every connection task. Dropping it aborts
/// them all.
#[derive(Debug)]
pub struct IpcHandle {
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl IpcHandle {
    /// Stop accepting, abort open connections, and wait up to `grace` for the
    /// accept task to finish before aborting it.
    pub async fn shutdown(mut self, grace: Duration) {
        if let Some(signal) = self.shutdown.take() {
            // The task may already be gone; that is the goal anyway.
            let _ = signal.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(grace, &mut task).await.is_err()
        {
            task.abort();
        }
    }

    /// True once the accept task has finished.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for IpcHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Serve `listener` until the handle is shut down. Must run inside a tokio
/// runtime. Connections from any uid but `config.agent_uid` are closed before
/// a byte is read.
pub fn serve<C>(
    listener: UnixListener,
    dispatcher: Arc<Dispatcher<C>>,
    subscribers: Arc<Subscribers>,
    config: IpcConfig,
) -> IpcHandle
where
    C: Commands + Send + 'static,
{
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut connections: JoinSet<()> = JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                Some(_) = connections.join_next() => {}
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        if connections.len() >= config.max_connections {
                            continue;
                        }
                        connections.spawn(serve_connection(
                            stream,
                            Arc::clone(&dispatcher),
                            Arc::clone(&subscribers),
                            config.agent_uid,
                        ));
                    }
                    // Descriptor exhaustion and the like: do not spin.
                    Err(_) => tokio::time::sleep(ACCEPT_BACKOFF).await,
                },
            }
        }
        connections.abort_all();
        // Aborted tasks finish at their next await; bound the wait anyway.
        let _ = tokio::time::timeout(SHUTDOWN_REAP, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
    });
    IpcHandle {
        shutdown: Some(shutdown_tx),
        task: Some(task),
    }
}

async fn serve_connection<C: Commands>(
    stream: UnixStream,
    dispatcher: Arc<Dispatcher<C>>,
    subscribers: Arc<Subscribers>,
    agent_uid: u32,
) {
    let Ok(peer) = stream.peer_cred() else {
        return;
    };
    if !peer_allowed(peer.uid(), agent_uid) {
        return;
    }
    let (reader, writer) = split(stream);
    let mut conn = Connection {
        dispatcher,
        subscribers,
        writer,
        scratch: Vec::with_capacity(KEEP_BUFFER),
        replay: ReplayCache::default(),
        subscription: None,
        subscribe_id: 0,
    };
    // Any I/O error just ends the connection.
    let _ = conn.run(reader).await;
}

struct Connection<C: Commands> {
    dispatcher: Arc<Dispatcher<C>>,
    subscribers: Arc<Subscribers>,
    writer: WriteHalf<UnixStream>,
    scratch: Vec<u8>,
    replay: ReplayCache,
    subscription: Option<Subscription>,
    subscribe_id: u64,
}

/// Waits for the next pushed event, or forever when not subscribed.
async fn next_event(
    subscription: &mut Option<Subscription>,
) -> Option<Arc<crate::application::ipc::EventDto>> {
    match subscription {
        Some(sub) => sub.next().await,
        None => std::future::pending().await,
    }
}

impl<C: Commands> Connection<C> {
    async fn run(&mut self, reader: ReadHalf<UnixStream>) -> io::Result<()> {
        let mut reader = BufReader::with_capacity(KEEP_BUFFER, reader);
        let mut line: Vec<u8> = Vec::with_capacity(KEEP_BUFFER);
        loop {
            tokio::select! {
                frame = read_line(&mut reader, &mut line, MAX_LINE_BYTES, PARTIAL_LINE_TIMEOUT) => {
                    match frame? {
                        Frame::Eof => return Ok(()),
                        Frame::TooLong => {
                            let reply = Response::error(code::TOO_LARGE, "line exceeds 64 KiB");
                            self.reply(0, reply).await?;
                            return Ok(());
                        }
                        Frame::Line => {
                            if !line.is_empty() {
                                self.handle_line(&line).await?;
                            }
                            line.clear();
                            line.shrink_to(KEEP_BUFFER);
                        }
                    }
                }
                event = next_event(&mut self.subscription) => {
                    if let Some(event) = event {
                        let push = Response::Event((*event).clone());
                        self.reply(self.subscribe_id, push).await?;
                    } else {
                        let behind = self.subscription.as_ref().is_some_and(Subscription::overflowed);
                        if behind {
                            self.reply(self.subscribe_id, Response::Resync).await?;
                        }
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn reply(&mut self, id: u64, body: Response) -> io::Result<()> {
        let envelope = Envelope::new(id, body);
        write_line(
            &mut self.writer,
            &envelope,
            &mut self.scratch,
            WRITE_TIMEOUT,
        )
        .await
    }

    async fn handle_line(&mut self, line: &[u8]) -> io::Result<()> {
        let envelope = match serde_json::from_slice::<Envelope<Request>>(line) {
            Ok(envelope) => envelope,
            Err(e) => {
                let id = serde_json::from_slice::<IdOnly>(line).map_or(0, |parsed| parsed.id);
                let detail: String = e.to_string().chars().take(ERROR_ECHO_CHARS).collect();
                return self
                    .reply(id, Response::error(code::MALFORMED, detail))
                    .await;
            }
        };
        let Envelope { v, id, body } = envelope;
        if v != PROTOCOL_VERSION {
            let message = format!("expected protocol version {PROTOCOL_VERSION}");
            return self
                .reply(id, Response::error(code::UNSUPPORTED_VERSION, message))
                .await;
        }
        if matches!(body, Request::SubscribeEvents(_)) {
            let response = self.subscribe(id);
            return self.reply(id, response).await;
        }
        let response = self.run_request(id, body).await;
        self.reply(id, response).await
    }

    fn subscribe(&mut self, id: u64) -> Response {
        if self.subscription.is_some() {
            return Response::error(code::INVALID, "already subscribed");
        }
        match self.subscribers.subscribe() {
            Ok(subscription) => {
                self.subscription = Some(subscription);
                self.subscribe_id = id;
                Response::Ok
            }
            Err(full) => Response::error(code::BUSY, full.to_string()),
        }
    }

    async fn run_request(&mut self, id: u64, request: Request) -> Response {
        if !request.is_command() {
            return self.dispatcher.dispatch(request).await;
        }
        match self.replay.lookup(id, &request) {
            Lookup::Replay(stored) => return stored.clone(),
            Lookup::Conflict => {
                return Response::error(code::INVALID, "request id reused for a different request");
            }
            Lookup::Fresh => {}
        }
        let response = self.dispatcher.dispatch(request.clone()).await;
        self.replay.record(id, request, response.clone());
        response
    }
}
