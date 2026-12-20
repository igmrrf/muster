//! NDJSON protocol over the `muster.sock` Unix domain socket, plus a blocking std client
//! (ADR-0007, SPEC §13.2).
//!
//! Every message is one JSON object per line. Clients send requests:
//!
//! ```text
//! {"id":1,"cmd":"ping"}
//! {"cmd":"notify_changed","source":"cli"}
//! {"cmd":"refresh","source":"hn","due":false}
//! {"cmd":"subscribe"}
//! ```
//!
//! The server answers each request with a `response` line (echoing `id`) and pushes `event`
//! lines (`db_changed`, `sync_status`, `reminder_fired`) to subscribed clients:
//!
//! ```text
//! {"type":"response","id":1,"ok":true,"cmd":"ping","data":{"pong":true,"pid":4242}}
//! {"type":"response","ok":false,"error":{"code":"malformed","message":"..."}}
//! {"type":"event","event":"db_changed","data":{"source":"cli"}}
//! ```
//!
//! The client uses `std::os::unix::net::UnixStream`, so CLI commands that ping the daemon never
//! start an async runtime.

use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Longest accepted request line in bytes; longer lines get a `line_too_long` error.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// macOS `sockaddr_un.sun_path` holds 104 bytes including the trailing NUL.
pub const MAX_SOCKET_PATH_BYTES: usize = 103;

/// Default timeout for short requests (`ping`, `status`, `notify_changed`, `stop`).
pub const SHORT_TIMEOUT: Duration = Duration::from_millis(1500);

/// Timeout used by the best-effort `notify_changed` ping after CLI writes.
pub const NOTIFY_TIMEOUT: Duration = Duration::from_millis(200);

/// Errors from the IPC client or server.
#[derive(Debug, Error)]
pub enum IpcError {
    /// The socket path does not fit in `sockaddr_un`.
    #[error(
        "socket path is {len} bytes, longer than the {max}-byte Unix socket limit: {path} (set a shorter XDG_STATE_HOME)"
    )]
    PathTooLong {
        path: String,
        len: usize,
        max: usize,
    },
    /// No daemon is listening (socket missing or connection refused).
    #[error("daemon not running ({0})")]
    NotRunning(String),
    /// The daemon did not answer in time.
    #[error("daemon did not respond within {0:?}")]
    Timeout(Duration),
    /// The daemon answered with an error.
    #[error("daemon error ({code}): {message}")]
    Remote { code: String, message: String },
    /// The connection closed before a response arrived.
    #[error("daemon closed the connection")]
    Closed,
    /// A line could not be parsed.
    #[error("invalid message from daemon: {0}")]
    Protocol(String),
    /// Another socket error.
    #[error("socket error: {0}")]
    Io(#[from] io::Error),
}

/// Reject socket paths that cannot be bound or connected on macOS.
pub fn check_socket_path(path: &Path) -> Result<(), IpcError> {
    let len = path.as_os_str().len();
    if len > MAX_SOCKET_PATH_BYTES {
        return Err(IpcError::PathTooLong {
            path: path.display().to_string(),
            len,
            max: MAX_SOCKET_PATH_BYTES,
        });
    }
    Ok(())
}

/// A client request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Liveness check.
    Ping,
    /// The sender wrote to SQLite; the daemon fans `db_changed` out to subscribers.
    NotifyChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// Run integration sync / outbox flush now.
    Sync {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default)]
        full: bool,
    },
    /// Refresh feeds now (all due/enabled sources, or one source).
    Refresh {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default)]
        due: bool,
    },
    /// Daemon, lease, socket and job status.
    Status,
    /// Shut the daemon down cleanly.
    Stop,
    /// Receive server-push events on this connection.
    Subscribe,
}

impl Request {
    /// Wire name of the command.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Ping => "ping",
            Self::NotifyChanged { .. } => "notify_changed",
            Self::Sync { .. } => "sync",
            Self::Refresh { .. } => "refresh",
            Self::Status => "status",
            Self::Stop => "stop",
            Self::Subscribe => "subscribe",
        }
    }
}

/// A request line: optional correlation `id` plus the flattened command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(flatten)]
    pub request: Request,
}

/// Machine-readable error body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// `malformed`, `line_too_long`, `busy`, `user`, `not_found`, `network`, `internal`.
    pub code: String,
    pub message: String,
}

/// Server-push event kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// SQLite changed (CLI/TUI write, scheduler job); reload.
    DbChanged,
    /// Integration sync state changed.
    SyncStatus,
    /// The daemon posted a reminder notification.
    ReminderFired,
}

impl EventKind {
    /// Wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DbChanged => "db_changed",
            Self::SyncStatus => "sync_status",
            Self::ReminderFired => "reminder_fired",
        }
    }
}

/// One line sent by the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Answer to a request.
    Response(Response),
    /// Server-push event.
    Event(Event),
}

/// Answer to one request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

impl Response {
    /// Successful response.
    #[must_use]
    pub fn ok(id: Option<u64>, cmd: &str, data: Value) -> Self {
        Self {
            id,
            ok: true,
            cmd: Some(cmd.to_owned()),
            data,
            error: None,
        }
    }

    /// Error response.
    #[must_use]
    pub fn error(
        id: Option<u64>,
        cmd: Option<&str>,
        code: &str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id,
            ok: false,
            cmd: cmd.map(str::to_owned),
            data: Value::Null,
            error: Some(ErrorBody {
                code: code.to_owned(),
                message: message.into(),
            }),
        }
    }

    /// Convert an error response into [`IpcError::Remote`].
    pub fn into_result(self) -> Result<Value, IpcError> {
        if self.ok {
            Ok(self.data)
        } else {
            let body = self.error.unwrap_or(ErrorBody {
                code: "internal".to_owned(),
                message: "unknown daemon error".to_owned(),
            });
            Err(IpcError::Remote {
                code: body.code,
                message: body.message,
            })
        }
    }
}

/// A server-push event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: EventKind,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

/// Serialise `msg` as one NDJSON line (with trailing newline).
#[must_use]
pub fn encode_line<T: Serialize>(msg: &T) -> String {
    let mut s = serde_json::to_string(msg).unwrap_or_else(|_| "{}".to_owned());
    s.push('\n');
    s
}

/// Result of setting a socket timeout, with EINVAL treated as success: macOS (BSD)
/// `setsockopt` fails with EINVAL once the peer has shut the connection down, even when its
/// last reply is still buffered (P-121: the daemon answers `stop`, then closes). A closed
/// socket never blocks, so the following read returns the buffered data, then end-of-file,
/// and a write fails with a broken pipe. The server uses it too (P-135): a client may write
/// its request and close before `serve_client` sets the timeouts.
pub(crate) fn set_timeout_unless_closed(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.raw_os_error() == Some(EINVAL) => Ok(()),
        other => other,
    }
}

/// `EINVAL` (22 on macOS, the BSDs and Linux).
const EINVAL: i32 = 22;

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Blocking NDJSON client over `muster.sock`.
#[derive(Debug)]
pub struct Client {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    next_id: u64,
    pending: Vec<u8>,
}

impl Client {
    /// Connect to the daemon socket. Fails fast with [`IpcError::NotRunning`] when nobody
    /// listens (connecting to a Unix socket never waits for a remote host).
    pub fn connect(path: &Path) -> Result<Self, IpcError> {
        check_socket_path(path)?;
        let stream = UnixStream::connect(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                IpcError::NotRunning(format!("{}: {e}", path.display()))
            }
            _ => IpcError::Io(e),
        })?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self {
            writer: stream,
            reader,
            next_id: 1,
            pending: Vec::new(),
        })
    }

    /// Send `request` and wait up to `timeout` for its response (events are skipped).
    pub fn request(&mut self, request: Request, timeout: Duration) -> Result<Response, IpcError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&RequestEnvelope {
            id: Some(id),
            request,
        })?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(IpcError::Timeout(timeout));
            }
            match self.read_message(left)? {
                None => return Err(IpcError::Timeout(timeout)),
                Some(ServerMessage::Response(r)) if r.id.is_none() || r.id == Some(id) => {
                    return Ok(r);
                }
                Some(_) => {}
            }
        }
    }

    /// Send a request without waiting for the answer.
    pub fn send(&mut self, envelope: &RequestEnvelope) -> Result<(), IpcError> {
        set_timeout_unless_closed(self.writer.set_write_timeout(Some(SHORT_TIMEOUT)))?;
        self.writer.write_all(encode_line(envelope).as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    /// Subscribe to server-push events on this connection.
    pub fn subscribe(&mut self, timeout: Duration) -> Result<(), IpcError> {
        self.request(Request::Subscribe, timeout)?.into_result()?;
        Ok(())
    }

    /// Read the next server line, waiting at most `timeout`. `Ok(None)` on timeout.
    pub fn read_message(&mut self, timeout: Duration) -> Result<Option<ServerMessage>, IpcError> {
        let timeout = timeout.max(Duration::from_millis(1));
        set_timeout_unless_closed(self.reader.get_ref().set_read_timeout(Some(timeout)))?;
        loop {
            match self.reader.read_until(b'\n', &mut self.pending) {
                Ok(0) => return Err(IpcError::Closed),
                Ok(_) if self.pending.ends_with(b"\n") => {
                    let line = std::mem::take(&mut self.pending);
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim();
                    if text.is_empty() {
                        continue;
                    }
                    return serde_json::from_str(text)
                        .map(Some)
                        .map_err(|e| IpcError::Protocol(e.to_string()));
                }
                Ok(_) => return Err(IpcError::Closed),
                Err(e) if is_timeout(&e) => return Ok(None),
                Err(e) => return Err(IpcError::Io(e)),
            }
        }
    }

    /// Wait up to `timeout` for the next event (responses are skipped).
    pub fn next_event(&mut self, timeout: Duration) -> Result<Option<Event>, IpcError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.read_message(left)? {
                None => return Ok(None),
                Some(ServerMessage::Event(e)) => return Ok(Some(e)),
                Some(ServerMessage::Response(_)) if !left.is_zero() => {}
                Some(ServerMessage::Response(_)) => return Ok(None),
            }
        }
    }
}

/// Connect, send one request, and return its data (or the daemon's error).
pub fn request_once(path: &Path, request: Request, timeout: Duration) -> Result<Value, IpcError> {
    let mut client = Client::connect(path)?;
    client.request(request, timeout)?.into_result()
}

/// Whether a daemon answers `ping` on `path`.
#[must_use]
pub fn daemon_alive(path: &Path) -> bool {
    request_once(path, Request::Ping, SHORT_TIMEOUT).is_ok()
}

/// Best-effort, non-blocking `notify_changed` after a local write. Never fails: returns
/// `true` only when a daemon acknowledged it within [`NOTIFY_TIMEOUT`].
#[must_use]
pub fn notify_changed_best_effort(path: &Path, source: &str) -> bool {
    if !path.exists() {
        return false;
    }
    let Ok(mut client) = Client::connect(path) else {
        return false;
    };
    client
        .request(
            Request::NotifyChanged {
                source: Some(source.to_owned()),
            },
            NOTIFY_TIMEOUT,
        )
        .is_ok_and(|r| r.ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client_on(stream: UnixStream) -> Client {
        Client {
            reader: BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
            next_id: 1,
            pending: Vec::new(),
        }
    }

    /// P-121 (daemon_ipc flake: `Io(EINVAL)` from `request(Stop)`): the daemon answers `stop`
    /// and closes the connection while shutting down. When that happens before the client sets
    /// its read timeout, macOS `setsockopt(SO_RCVTIMEO)` fails with EINVAL although the reply
    /// is already buffered. The client must still read the buffered reply.
    #[test]
    fn p121_reply_buffered_before_the_peer_closed_is_still_read() {
        use std::io::Write as _;
        let (client_side, server_side) = UnixStream::pair().unwrap();
        let mut client = client_on(client_side);
        let reply = Response {
            id: Some(1),
            ok: true,
            cmd: Some("stop".into()),
            data: serde_json::json!({ "stopping": true }),
            error: None,
        };
        (&server_side)
            .write_all(encode_line(&ServerMessage::Response(reply.clone())).as_bytes())
            .unwrap();
        server_side.shutdown(std::net::Shutdown::Both).unwrap();
        drop(server_side);
        let got = client.read_message(Duration::from_secs(2)).unwrap();
        assert_eq!(got, Some(ServerMessage::Response(reply)));
        // After the buffered reply the closed connection reads as closed, not as an I/O error.
        assert!(matches!(
            client.read_message(Duration::from_secs(2)),
            Err(IpcError::Closed)
        ));
    }

    #[test]
    fn requests_round_trip_as_ndjson() {
        let cases = [
            (Request::Ping, r#"{"cmd":"ping"}"#),
            (
                Request::NotifyChanged {
                    source: Some("cli".into()),
                },
                r#"{"cmd":"notify_changed","source":"cli"}"#,
            ),
            (
                Request::Refresh {
                    source: None,
                    due: false,
                },
                r#"{"cmd":"refresh","due":false}"#,
            ),
            (Request::Stop, r#"{"cmd":"stop"}"#),
        ];
        for (req, wire) in cases {
            let env = RequestEnvelope {
                id: None,
                request: req.clone(),
            };
            assert_eq!(encode_line(&env), format!("{wire}\n"));
            let back: RequestEnvelope = serde_json::from_str(wire).unwrap();
            assert_eq!(back.request, req);
        }
        let with_id: RequestEnvelope = serde_json::from_str(r#"{"id":7,"cmd":"status"}"#).unwrap();
        assert_eq!(with_id.id, Some(7));
        assert_eq!(with_id.request, Request::Status);
        // Optional fields default.
        let sync: RequestEnvelope = serde_json::from_str(r#"{"cmd":"sync"}"#).unwrap();
        assert_eq!(
            sync.request,
            Request::Sync {
                provider: None,
                full: false
            }
        );
    }

    #[test]
    fn server_messages_are_tagged() {
        let ev = ServerMessage::Event(Event {
            event: EventKind::DbChanged,
            data: serde_json::json!({"source": "cli"}),
        });
        assert_eq!(
            encode_line(&ev),
            "{\"type\":\"event\",\"event\":\"db_changed\",\"data\":{\"source\":\"cli\"}}\n"
        );
        let err = ServerMessage::Response(Response::error(None, None, "malformed", "bad"));
        let line = encode_line(&err);
        assert!(
            line.starts_with(r#"{"type":"response","ok":false"#),
            "{line}"
        );
    }

    #[test]
    fn long_socket_paths_are_rejected_cleanly() {
        let long = Path::new("/tmp").join("x".repeat(120)).join("muster.sock");
        let err = check_socket_path(&long).unwrap_err();
        assert!(matches!(err, IpcError::PathTooLong { .. }));
        assert!(err.to_string().contains("XDG_STATE_HOME"));
        assert!(matches!(
            Client::connect(&long),
            Err(IpcError::PathTooLong { .. })
        ));
        assert!(!notify_changed_best_effort(&long, "cli"));
    }

    #[test]
    fn missing_socket_is_not_running_and_notify_is_instant() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("muster.sock");
        assert!(matches!(
            Client::connect(&sock),
            Err(IpcError::NotRunning(_))
        ));
        let t0 = Instant::now();
        assert!(!notify_changed_best_effort(&sock, "cli"));
        assert!(t0.elapsed() < Duration::from_millis(100));
    }
}
