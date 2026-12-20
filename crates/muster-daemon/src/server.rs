//! NDJSON Unix socket server: accept loop, per-client threads, bounded line reader, and the
//! subscriber [`Hub`] that fans server-push events out (ADR-0007).
//!
//! Built on `std::os::unix::net` threads rather than an async runtime: the request rate is tiny
//! and every handler ends up in synchronous SQLite work anyway.

use std::fs;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

use crate::ipc::{
    Event, EventKind, IpcError, MAX_LINE_BYTES, Request, RequestEnvelope, Response, ServerMessage,
    check_socket_path, encode_line, set_timeout_unless_closed,
};

/// Maximum concurrently connected clients; extra connections get a `busy` error.
pub const MAX_CLIENTS: usize = 64;

/// How often blocked accept/read loops re-check the shutdown flag.
const POLL: Duration = Duration::from_millis(100);

/// Write timeout for responses and pushed events (a stuck subscriber is dropped).
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// What a handler decided for one request.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Success with a JSON payload.
    Ok(Value),
    /// Failure with an error code (`user`, `not_found`, `network`, `internal`, ...).
    Err { code: String, message: String },
}

impl Reply {
    /// Shorthand for an error reply.
    #[must_use]
    pub fn err(code: &str, message: impl Into<String>) -> Self {
        Self::Err {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

/// Request handler implemented by the daemon (and by test doubles).
pub trait Handler: Send + Sync {
    /// Handle one request (never `Subscribe`, which the server handles itself).
    fn handle(&self, request: &Request, hub: &Hub) -> Reply;
}

type SharedWriter = Arc<Mutex<UnixStream>>;

/// Events queued per subscriber before it counts as stuck and is dropped.
const SUBSCRIBER_QUEUE: usize = 256;

/// A subscribed client. Events go through a bounded queue drained by its own writer thread, so
/// a client that stops reading never stalls a broadcast, or the `notify_changed` reply that
/// triggered it, under the hub mutex (ticket 28 P-51).
struct Subscriber {
    id: u64,
    queue: std::sync::mpsc::SyncSender<String>,
    /// Second handle on the socket, used to shut a dropped subscriber down without waiting for
    /// the writer lock (its writer thread may be blocked in a write).
    control: Option<UnixStream>,
}

impl Subscriber {
    fn close(&self) {
        if let Some(c) = &self.control {
            let _ = c.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Registry of subscribed clients.
#[derive(Default)]
pub struct Hub {
    subscribers: Mutex<Vec<Subscriber>>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("subscribers", &self.subscriber_count())
            .finish()
    }
}

impl Hub {
    /// Push `event` to every subscriber; subscribers whose socket fails are dropped.
    /// Returns how many subscribers received it.
    ///
    /// Never blocks on a socket: each event is queued for the subscriber's writer thread. A
    /// subscriber whose queue is full (it stopped reading) or whose writer failed is dropped
    /// and its socket shut down. Returns how many subscribers the event was queued for.
    pub fn broadcast(&self, event: EventKind, data: Value) -> usize {
        let line = encode_line(&ServerMessage::Event(Event { event, data }));
        let Ok(mut subs) = self.subscribers.lock() else {
            return 0;
        };
        subs.retain(|s| match s.queue.try_send(line.clone()) {
            Ok(()) => true,
            Err(_) => {
                tracing::debug!(client = s.id, "dropping a subscriber that stopped reading");
                s.close();
                false
            }
        });
        subs.len()
    }

    /// Number of subscribed clients.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.subscribers.lock().map(|s| s.len()).unwrap_or(0)
    }

    fn add(&self, id: u64, writer: SharedWriter) {
        let Ok(mut subs) = self.subscribers.lock() else {
            return;
        };
        if subs.iter().any(|s| s.id == id) {
            return;
        }
        let control = writer.lock().ok().and_then(|w| w.try_clone().ok());
        let (queue, rx) = std::sync::mpsc::sync_channel::<String>(SUBSCRIBER_QUEUE);
        let spawned = std::thread::Builder::new()
            .name(format!("muster-ipc-events-{id}"))
            .spawn(move || {
                // Ends when the hub drops the sender or a write fails (the receiver then goes
                // away, so the next broadcast drops this subscriber).
                while let Ok(line) = rx.recv() {
                    if write_line(&writer, &line).is_err() {
                        break;
                    }
                }
            });
        if spawned.is_ok() {
            subs.push(Subscriber { id, queue, control });
        }
    }

    fn remove(&self, id: u64) {
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.retain(|s| s.id != id);
        }
    }

    fn clear(&self) {
        if let Ok(mut subs) = self.subscribers.lock() {
            for s in subs.drain(..) {
                s.close();
            }
        }
    }
}

fn write_line(writer: &SharedWriter, line: &str) -> io::Result<()> {
    let mut w = writer
        .lock()
        .map_err(|_| io::Error::other("writer lock poisoned"))?;
    w.write_all(line.as_bytes())?;
    w.flush()
}

/// Outcome of a bounded line read.
#[derive(Debug, PartialEq, Eq)]
enum LineRead {
    Line(Vec<u8>),
    TooLong,
    Timeout,
    Eof,
}

/// Bounded NDJSON line reader that keeps partial input across read timeouts.
struct LineReader {
    inner: BufReader<UnixStream>,
    buf: Vec<u8>,
    discarding: bool,
}

impl LineReader {
    fn new(stream: UnixStream) -> Self {
        Self {
            inner: BufReader::new(stream),
            buf: Vec::new(),
            discarding: false,
        }
    }

    fn read(&mut self) -> io::Result<LineRead> {
        loop {
            let available = match self.inner.fill_buf() {
                Ok([]) => return Ok(LineRead::Eof),
                Ok(b) => b,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(LineRead::Timeout);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let newline = available.iter().position(|b| *b == b'\n');
            let take = newline.map_or(available.len(), |i| i + 1);
            if self.discarding {
                self.inner.consume(take);
                if newline.is_some() {
                    self.discarding = false;
                    self.buf.clear();
                }
                continue;
            }
            self.buf.extend_from_slice(&available[..take]);
            self.inner.consume(take);
            if self.buf.len() > MAX_LINE_BYTES + 1 {
                self.buf.clear();
                // Skip the remainder of this oversized line unless it already ended.
                self.discarding = newline.is_none();
                return Ok(LineRead::TooLong);
            }
            if newline.is_some() {
                return Ok(LineRead::Line(std::mem::take(&mut self.buf)));
            }
        }
    }
}

/// A bound NDJSON socket server.
pub struct IpcServer {
    path: PathBuf,
    hub: Arc<Hub>,
    shutdown: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
    clients: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl std::fmt::Debug for IpcServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpcServer")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// How an existing path at the socket location was handled on bind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleSocket {
    /// Nothing was there.
    None,
    /// A socket nobody listened on (crashed daemon) was removed and replaced.
    Replaced,
}

impl IpcServer {
    /// Bind `path` (mode `0600`), replacing a stale socket left by a crashed daemon, and start
    /// accepting clients. Callers must hold `daemon.lock` so a live socket is never replaced.
    pub fn bind(
        path: &Path,
        handler: Arc<dyn Handler>,
        shutdown: Arc<AtomicBool>,
    ) -> Result<(Self, StaleSocket), IpcError> {
        check_socket_path(path)?;
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let stale = clear_stale_socket(path)?;
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let hub = Arc::new(Hub::default());
        let clients: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let accept = {
            let hub = Arc::clone(&hub);
            let shutdown = Arc::clone(&shutdown);
            let clients = Arc::clone(&clients);
            std::thread::Builder::new()
                .name("muster-ipc-accept".to_owned())
                .spawn(move || accept_loop(&listener, &handler, &hub, &shutdown, &clients))?
        };
        Ok((
            Self {
                path: path.to_path_buf(),
                hub,
                shutdown,
                accept: Some(accept),
                clients,
            },
            stale,
        ))
    }

    /// Subscriber hub for broadcasting events.
    #[must_use]
    pub fn hub(&self) -> Arc<Hub> {
        Arc::clone(&self.hub)
    }

    /// Socket path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop accepting, disconnect clients, join threads, and remove the socket file.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Remove the path first so no new client can connect while we drain.
        let _ = fs::remove_file(&self.path);
        if let Some(h) = self.accept.take() {
            let _ = h.join();
        }
        self.hub.clear();
        let handles: Vec<_> = self
            .clients
            .lock()
            .map(|mut c| c.drain(..).collect())
            .unwrap_or_default();
        for h in handles {
            let _ = h.join();
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        if self.accept.is_some() {
            self.stop();
        }
    }
}

/// Make the socket's directory (`$XDG_STATE_HOME/muster`) private (`0700`) before binding.
///
/// The directory usually exists already, created `0755` by `daemon.lock` or logging, so the mode
/// is tightened whenever group/other bits are set, not only on creation. A private directory also
/// closes the window between `bind` and the socket's `chmod 0600` (no `umask` call: the workspace
/// forbids `unsafe`): no other user can reach the socket through it in that window.
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mode = fs::metadata(dir)?.permissions().mode();
    if mode & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Remove a socket at `path` that nobody listens on. A live socket or a non-socket file is
/// left alone and reported as an error.
fn clear_stale_socket(path: &Path) -> Result<StaleSocket, IpcError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(StaleSocket::None),
        Err(e) => return Err(e.into()),
    };
    if !meta.file_type().is_socket() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists and is not a socket", path.display()),
        )));
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(IpcError::Io(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another process is listening on {}", path.display()),
        ))),
        Err(_) => {
            fs::remove_file(path)?;
            tracing::info!(socket = %path.display(), "replaced stale daemon socket");
            Ok(StaleSocket::Replaced)
        }
    }
}

fn accept_loop(
    listener: &UnixListener,
    handler: &Arc<dyn Handler>,
    hub: &Arc<Hub>,
    shutdown: &Arc<AtomicBool>,
    clients: &Arc<Mutex<Vec<JoinHandle<()>>>>,
) {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let active = Arc::new(AtomicUsize::new(0));
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                if active.load(Ordering::SeqCst) >= MAX_CLIENTS {
                    let mut s = stream;
                    let _ = s.set_write_timeout(Some(WRITE_TIMEOUT));
                    let _ = s.write_all(
                        encode_line(&ServerMessage::Response(Response::error(
                            None,
                            None,
                            "busy",
                            "too many clients",
                        )))
                        .as_bytes(),
                    );
                    continue;
                }
                let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
                let handler = Arc::clone(handler);
                let hub = Arc::clone(hub);
                let shutdown = Arc::clone(shutdown);
                let active_c = Arc::clone(&active);
                active.fetch_add(1, Ordering::SeqCst);
                let spawned = std::thread::Builder::new()
                    .name(format!("muster-ipc-client-{id}"))
                    .spawn(move || {
                        if let Err(err) = serve_client(id, stream, &*handler, &hub, &shutdown) {
                            tracing::debug!(%err, client = id, "ipc client ended with error");
                        }
                        hub.remove(id);
                        active_c.fetch_sub(1, Ordering::SeqCst);
                    });
                match spawned {
                    Ok(h) => {
                        if let Ok(mut c) = clients.lock() {
                            c.retain(|h| !h.is_finished());
                            c.push(h);
                        }
                    }
                    Err(err) => {
                        active.fetch_sub(1, Ordering::SeqCst);
                        tracing::warn!(%err, "failed to spawn ipc client thread");
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(POLL / 4),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                tracing::warn!(err = %e, "ipc accept failed");
                std::thread::sleep(POLL);
            }
        }
    }
}

fn serve_client(
    id: u64,
    stream: UnixStream,
    handler: &dyn Handler,
    hub: &Hub,
    shutdown: &AtomicBool,
) -> io::Result<()> {
    // P-135: a client that wrote its request and closed at once makes these fail with EINVAL
    // on macOS; the buffered request is still read and handled.
    set_timeout_unless_closed(stream.set_read_timeout(Some(POLL)))?;
    set_timeout_unless_closed(stream.set_write_timeout(Some(WRITE_TIMEOUT)))?;
    let writer: SharedWriter = Arc::new(Mutex::new(stream.try_clone()?));
    let mut reader = LineReader::new(stream);
    while !shutdown.load(Ordering::SeqCst) {
        let line = match reader.read()? {
            LineRead::Eof => return Ok(()),
            LineRead::Timeout => continue,
            LineRead::TooLong => {
                let resp = Response::error(
                    None,
                    None,
                    "line_too_long",
                    format!("request line exceeds {MAX_LINE_BYTES} bytes"),
                );
                write_line(&writer, &encode_line(&ServerMessage::Response(resp)))?;
                continue;
            }
            LineRead::Line(bytes) => bytes,
        };
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<RequestEnvelope>(text) {
            Err(e) => {
                let id_hint = serde_json::from_str::<Value>(text)
                    .ok()
                    .and_then(|v| v.get("id").and_then(Value::as_u64));
                Response::error(id_hint, None, "malformed", format!("invalid request: {e}"))
            }
            Ok(env) => {
                let cmd = env.request.name();
                if env.request == Request::Subscribe {
                    // Answer first so no event can overtake the subscribe response.
                    let resp = Response::ok(env.id, cmd, json!({ "subscribed": true }));
                    write_line(&writer, &encode_line(&ServerMessage::Response(resp)))?;
                    hub.add(id, Arc::clone(&writer));
                    continue;
                } else {
                    match handler.handle(&env.request, hub) {
                        Reply::Ok(data) => Response::ok(env.id, cmd, data),
                        Reply::Err { code, message } => {
                            Response::error(env.id, Some(cmd), &code, message)
                        }
                    }
                }
            }
        };
        write_line(&writer, &encode_line(&ServerMessage::Response(resp)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records every request it handles.
    #[derive(Default)]
    struct Recording(Mutex<Vec<Request>>);

    impl Handler for Recording {
        fn handle(&self, request: &Request, _hub: &Hub) -> Reply {
            self.0.lock().unwrap().push(request.clone());
            Reply::Ok(json!({}))
        }
    }

    /// Ticket 26 P-135 (P-121 on the server side): a client writes a request and shuts the
    /// connection down before `serve_client` sets its socket timeouts. macOS
    /// `setsockopt(SO_RCVTIMEO)` then fails with EINVAL; the buffered request must still be
    /// handled instead of dropped.
    #[test]
    fn p135_request_buffered_before_the_client_closed_is_still_handled() {
        let (server_side, client_side) = UnixStream::pair().unwrap();
        let line = encode_line(&RequestEnvelope {
            id: Some(1),
            request: Request::NotifyChanged {
                source: Some("cli".into()),
            },
        });
        (&client_side).write_all(line.as_bytes()).unwrap();
        client_side.shutdown(std::net::Shutdown::Both).unwrap();
        drop(client_side);
        let handler = Recording::default();
        let hub = Hub::default();
        let shutdown = AtomicBool::new(false);
        // The reply cannot be written (the client is gone); that error is expected.
        let _ = serve_client(1, server_side, &handler, &hub, &shutdown);
        assert_eq!(
            *handler.0.lock().unwrap(),
            vec![Request::NotifyChanged {
                source: Some("cli".into())
            }]
        );
    }

    /// Ticket 28 P-51: a subscriber that stops reading never stalls a broadcast (or the
    /// `notify_changed` reply that triggers it); it is dropped once its queue overflows.
    #[test]
    fn p51_a_subscriber_that_never_reads_does_not_stall_broadcasts() {
        let hub = Hub::default();
        let (server_side, _client_side) = UnixStream::pair().unwrap();
        server_side.set_write_timeout(Some(WRITE_TIMEOUT)).unwrap();
        hub.add(1, Arc::new(Mutex::new(server_side)));
        let data = json!({ "pad": "x".repeat(1024) });
        let mut worst = Duration::ZERO;
        for _ in 0..400 {
            let started = std::time::Instant::now();
            hub.broadcast(EventKind::DbChanged, data.clone());
            worst = worst.max(started.elapsed());
        }
        assert!(
            worst < Duration::from_millis(100),
            "worst broadcast took {worst:?}"
        );
        assert_eq!(
            hub.subscriber_count(),
            0,
            "the stuck subscriber was dropped"
        );
    }

    /// A reading subscriber still gets every event, in order.
    #[test]
    fn p51_a_reading_subscriber_gets_events_in_order() {
        let hub = Hub::default();
        let (server_side, client_side) = UnixStream::pair().unwrap();
        server_side.set_write_timeout(Some(WRITE_TIMEOUT)).unwrap();
        hub.add(7, Arc::new(Mutex::new(server_side)));
        for n in 0..50 {
            assert_eq!(hub.broadcast(EventKind::DbChanged, json!({ "n": n })), 1);
        }
        client_side
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(client_side).lines();
        for n in 0..50 {
            let line = lines.next().unwrap().unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["data"]["n"], n, "{line}");
        }
    }
}
