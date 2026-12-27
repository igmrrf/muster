//! JSON-RPC 2.0 framing for the MCP stdio transport: one message per line, in both directions.
//!
//! Nothing here knows about tools or the store. A line is read with a hard size cap, classified
//! as a request, a notification or something to ignore, and answered with one compact JSON line.

use std::io::{self, BufRead};

use serde_json::{Map, Value, json};

/// Longest accepted input line in bytes. A longer line is discarded without being buffered.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Protocol revisions this server speaks, newest first.
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC and MCP error codes used by the server.
pub mod code {
    /// The line is not valid JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// Valid JSON that is not a JSON-RPC 2.0 request.
    pub const INVALID_REQUEST: i64 = -32600;
    /// Unknown method.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// Malformed parameters, an unknown tool, or tool arguments that break the schema.
    pub const INVALID_PARAMS: i64 = -32602;
    /// A handler failed unexpectedly.
    pub const INTERNAL_ERROR: i64 = -32603;
    /// `resources/read` for a URI the server does not serve.
    pub const RESOURCE_NOT_FOUND: i64 = -32002;
}

/// A protocol-level failure, sent as a JSON-RPC `error` object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    /// Build an error with `code`.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// `-32602`.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(code::INVALID_PARAMS, message)
    }
}

/// One classified input line.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A request: must be answered with the same `id`.
    Request {
        id: Value,
        method: String,
        params: Map<String, Value>,
    },
    /// A notification, or a response to a request this server never sent: no answer.
    Silent,
}

/// Classify one line. `Err` carries the `id` to answer with (`null` when it cannot be known).
pub fn classify(line: &str) -> Result<Incoming, (Value, RpcError)> {
    let value: Value = serde_json::from_str(line).map_err(|e| {
        (
            Value::Null,
            RpcError::new(code::PARSE_ERROR, format!("parse error: {e}")),
        )
    })?;
    let invalid = |id: Value, why: &str| {
        (
            id,
            RpcError::new(code::INVALID_REQUEST, format!("invalid request: {why}")),
        )
    };
    let obj = match value {
        Value::Object(obj) => obj,
        Value::Array(_) => {
            return Err(invalid(
                Value::Null,
                "batches are not supported, send one message per line",
            ));
        }
        _ => return Err(invalid(Value::Null, "expected a JSON object")),
    };
    // Only a string or number id can be echoed back.
    let id = match obj.get("id") {
        None => None,
        Some(v @ (Value::String(_) | Value::Number(_))) => Some(v.clone()),
        Some(_) => return Err(invalid(Value::Null, "`id` must be a string or a number")),
    };
    let reply_id = || id.clone().unwrap_or(Value::Null);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid(reply_id(), "`jsonrpc` must be \"2.0\""));
    }
    let method = match obj.get("method") {
        Some(Value::String(m)) => m.clone(),
        Some(_) => return Err(invalid(reply_id(), "`method` must be a string")),
        None if obj.contains_key("result") || obj.contains_key("error") => {
            return Ok(Incoming::Silent);
        }
        None => return Err(invalid(reply_id(), "missing `method`")),
    };
    let Some(id) = id else {
        return Ok(Incoming::Silent);
    };
    let params = match obj.get("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(p)) => p.clone(),
        Some(_) => {
            return Err((id, RpcError::invalid_params("`params` must be an object")));
        }
    };
    Ok(Incoming::Request { id, method, params })
}

/// Serialise a success response as one line (no trailing newline).
#[must_use]
pub fn success_line(id: &Value, result: &Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

/// Serialise an error response as one line (no trailing newline).
#[must_use]
pub fn error_line(id: &Value, error: &RpcError) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": error.code, "message": error.message },
    })
    .to_string()
}

/// One read from the input stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A complete line without its terminator.
    Text(String),
    /// A line longer than the cap; its bytes were dropped as they arrived.
    TooLong,
    /// A line that is not UTF-8.
    InvalidUtf8,
    /// End of input.
    Eof,
}

/// Read one `\n`-terminated line, holding at most `max` bytes of it in memory.
pub fn read_line_capped<R: BufRead>(input: &mut R, max: usize) -> io::Result<Line> {
    let mut acc: Vec<u8> = Vec::new();
    let mut too_long = false;
    let mut saw_bytes = false;
    loop {
        let buf = match input.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            if !saw_bytes {
                return Ok(Line::Eof);
            }
            break;
        }
        saw_bytes = true;
        let (chunk, used, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (&buf[..i], i + 1, true),
            None => (buf, buf.len(), false),
        };
        if !too_long {
            if acc.len() + chunk.len() > max {
                too_long = true;
                acc = Vec::new();
            } else {
                acc.extend_from_slice(chunk);
            }
        }
        input.consume(used);
        if done {
            break;
        }
    }
    if too_long {
        return Ok(Line::TooLong);
    }
    if acc.last() == Some(&b'\r') {
        acc.pop();
    }
    Ok(String::from_utf8(acc).map_or(Line::InvalidUtf8, Line::Text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_reader_drops_oversized_lines_and_keeps_reading() {
        let mut data = vec![b'x'; 5000];
        data.extend_from_slice(b"\nok\r\n\xff\xfe\nlast");
        let mut input = io::BufReader::with_capacity(64, data.as_slice());
        assert_eq!(read_line_capped(&mut input, 100).unwrap(), Line::TooLong);
        assert_eq!(
            read_line_capped(&mut input, 100).unwrap(),
            Line::Text("ok".into())
        );
        assert_eq!(
            read_line_capped(&mut input, 100).unwrap(),
            Line::InvalidUtf8
        );
        assert_eq!(
            read_line_capped(&mut input, 100).unwrap(),
            Line::Text("last".into())
        );
        assert_eq!(read_line_capped(&mut input, 100).unwrap(), Line::Eof);
    }

    #[test]
    fn a_line_of_exactly_the_cap_is_accepted() {
        let data = b"abcd\nabcde\n";
        let mut input = io::BufReader::with_capacity(2, data.as_slice());
        assert_eq!(
            read_line_capped(&mut input, 4).unwrap(),
            Line::Text("abcd".into())
        );
        assert_eq!(read_line_capped(&mut input, 4).unwrap(), Line::TooLong);
    }
}
