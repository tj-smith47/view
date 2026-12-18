//! The JSON-RPC frame and its newline-delimited stdio framing.
//!
//! The protocol's stdio transport is pinned in `docs/acp-v1-wire-capture.md`:
//! messages are JSON-RPC 2.0, UTF-8, delimited by `\n`, and MUST NOT contain
//! an embedded newline. Nothing here knows what a method means -- this
//! module carries frames, and the session layer above it is the only place
//! that names a method or a payload field.
//!
//! Hand-rolled rather than taken from the published protocol crate. That
//! crate is Apache-2.0 and actively maintained, so the licence and
//! maintenance tests both pass; what fails is the runtime. It is built on
//! `async-io`/`async-process`/`blocking` and carries tokio only as a
//! dev-dependency, so adopting it would put a second reactor and its
//! blocking pool into a process whose design pins exactly one async runtime
//! -- against a wire shape already captured, for a codec this size.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

/// The only `jsonrpc` value the protocol defines.
pub const JSONRPC_VERSION: &str = "2.0";

/// Anything that can go wrong carrying a frame.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    /// The child's stdin or stdout failed.
    #[error("agent stdio failed: {0}")]
    Io(#[from] std::io::Error),
    /// A line arrived that is not JSON, or is JSON of the wrong shape.
    #[error("agent sent a line that is not a JSON-RPC message: {0}")]
    Decode(#[from] serde_json::Error),
    /// A line that is not JSON at all: something the agent printed to its
    /// stdout that the protocol never carries. `prefix` is the start of the
    /// line, cleaned for display and cut short.
    #[error("the agent printed something that is not part of the protocol: \"{prefix}\"")]
    NotJson {
        /// The start of the line, at most [`NOT_JSON_PREFIX_CHARS`] characters.
        prefix: String,
    },
    /// A well-formed JSON object that is none of request, notification, or
    /// response. Distinguished from [`Self::Decode`] because the two call
    /// for different answers: bad JSON means the stream is unusable, while
    /// a well-formed frame of an unknown shape is one message to skip.
    #[error(
        "agent sent a JSON-RPC frame that is neither a request, a notification, nor a response"
    )]
    UnknownFrame,
    /// A line ran past [`MAX_FRAME_BYTES`] with no terminator in sight.
    #[error(
        "agent sent a frame larger than the {MAX_FRAME_BYTES} byte limit without terminating it"
    )]
    FrameTooLarge,
}

/// How much of a non-JSON line [`WireError::NotJson`] quotes.
pub const NOT_JSON_PREFIX_CHARS: usize = 60;

/// The start of `line`, cleaned for display and cut to
/// [`NOT_JSON_PREFIX_CHARS`] characters.
fn quoted_prefix(line: &str) -> String {
    let cleaned = view_core::printable::clean(line.trim());
    let mut prefix: String = cleaned.chars().take(NOT_JSON_PREFIX_CHARS).collect();
    if cleaned.chars().count() > NOT_JSON_PREFIX_CHARS {
        prefix.push_str("...");
    }
    prefix
}

/// The largest single frame this client will accumulate before giving up on
/// the stream.
///
/// The framing is newline-delimited and the reader is a child process's
/// stdout, so an agent that never writes a newline -- wedged mid-write,
/// streaming something that is not this protocol at all, or hostile --
/// otherwise grows one buffer without bound on the machine the editor is
/// running on. Far above any real frame: a whole-file `fs/write_text_file`
/// is the largest thing the protocol legitimately carries, and this leaves
/// room for one far bigger than any file a person edits.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// A JSON-RPC request id, spanning the whole domain the schema defines for
/// it: `null`, a signed 64-bit integer, or a string.
///
/// Untagged, because the wire carries the bare value with nothing to
/// discriminate on. Which of the three an agent uses is the agent's choice,
/// not this client's, and the schema's own description of the field is the
/// contract this type exists to keep: "The Server MUST reply with the same
/// value in the Response object." An id is therefore never re-encoded into
/// a shape of this crate's choosing -- it is carried and echoed verbatim.
///
/// Confined to this crate. The closed event vocabulary carries a
/// view-allocated `u64` instead, so nothing outside here ever learns that
/// the wire has three id shapes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// A numeric id. Signed: the schema says `int64`, and an agent
    /// numbering from a negative seed is conformant.
    Num(i64),
    /// A string id.
    Str(String),
    /// An explicit `null` id, which the schema allows and which is not the
    /// same thing as an absent `id` -- see [`JsonRpcMessage::id`].
    Null,
}

/// Distinguishes an absent `id` member from one explicitly set to `null`.
///
/// `Option<T>`'s own `Deserialize` maps a JSON `null` to `None`, which would
/// collapse the two: a request carrying `"id": null` would then classify as
/// a notification and never be answered. Deserializing the inner type
/// directly, with `#[serde(default)]` supplying `None` only when the member
/// is missing, keeps them apart.
fn absent_or_present<'de, D>(deserializer: D) -> Result<Option<RequestId>, D::Error>
where
    D: Deserializer<'de>,
{
    RequestId::deserialize(deserializer).map(Some)
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// The reserved code for a request whose answer was cancelled, pinned in
/// `docs/acp-v1-wire-capture.md`.
pub const REQUEST_CANCELLED: i64 = -32800;

/// The reserved code for a method the receiver does not implement.
pub const METHOD_NOT_FOUND: i64 = -32601;

/// The reserved code for a request whose parameters the receiver will not
/// act on.
///
/// This is what a refused `fs/read_text_file` or `fs/write_text_file`
/// answers with: the `ErrorCode` table pinned in
/// `docs/acp-v1-wire-capture.md` has no authorization code at all, and the
/// refused parameter really is the path.
pub const INVALID_PARAMS: i64 = -32602;

/// The reserved code for a request the receiver understood and could not
/// carry out.
pub const INTERNAL_ERROR: i64 = -32603;

/// The reserved code for a resource -- a file, in this client's case --
/// that was not found.
///
/// What a `fs/read_text_file` or `fs/write_text_file` inside the session
/// directory answers with when the path names nothing readable, pinned
/// beside the rest of the mapping in `docs/acp-v1-wire-capture.md`.
pub const RESOURCE_NOT_FOUND: i64 = -32002;

/// The reserved code `session/new` answers with when the agent requires
/// `authenticate` before a session can be created, pinned in
/// `docs/acp-v1-wire-capture.md`.
pub const AUTH_REQUIRED: i64 = -32000;

/// One frame, in the union shape JSON-RPC 2.0 actually puts on the wire.
///
/// A single struct with optional members rather than an untagged enum:
/// untagged decoding picks a variant by trying each in turn and reports a
/// useless error when every one fails, so a frame that is *almost* a
/// response would be indistinguishable from a frame that is almost a
/// request. Here the frame always decodes, and [`Self::classify`] is the one
/// place that decides which of the three it is -- and says which member was
/// missing when it is none of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcMessage {
    pub jsonrpc: String,
    /// `None` when the member is absent, which is what makes a frame a
    /// notification. `Some(RequestId::Null)` when it is present and null.
    #[serde(
        default,
        deserialize_with = "absent_or_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcMessage {
    /// A request: answered, so it carries an `id`.
    #[must_use]
    pub fn request(id: RequestId, method: &str, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(id),
            method: Some(method.to_string()),
            params: Some(params),
            result: None,
            error: None,
        }
    }

    /// A notification: one-way, so it carries no `id` and no answer is ever
    /// sent for it.
    #[must_use]
    pub fn notification(method: &str, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: None,
            method: Some(method.to_string()),
            params: Some(params),
            result: None,
            error: None,
        }
    }

    /// A successful answer to the request numbered `id`.
    #[must_use]
    pub fn response(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(id),
            method: None,
            params: None,
            result: Some(result),
            error: None,
        }
    }

    /// A failed answer to the request numbered `id`.
    #[must_use]
    pub fn error_response(id: RequestId, code: i64, message: &str) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(id),
            method: None,
            params: None,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.to_string(),
                data: None,
            }),
        }
    }

    /// Which of the three JSON-RPC message kinds this frame is.
    ///
    /// # Errors
    ///
    /// [`WireError::UnknownFrame`] when the frame is none of them.
    pub fn classify(self) -> Result<Incoming, WireError> {
        let params = self.params.unwrap_or(Value::Null);
        match (self.id, self.method) {
            (Some(id), Some(method)) => Ok(Incoming::Request { id, method, params }),
            (None, Some(method)) => Ok(Incoming::Notification { method, params }),
            (Some(id), None) => {
                // an error member wins over a result member when a
                // non-conforming agent sends both: the failure is the load-
                // bearing half, and treating such a frame as a success would
                // hand the session a result it has no reason to trust
                let outcome = match self.error {
                    Some(error) => Err(error),
                    None => Ok(self.result.unwrap_or(Value::Null)),
                };
                Ok(Incoming::Response { id, outcome })
            }
            (None, None) => Err(WireError::UnknownFrame),
        }
    }
}

/// A frame, sorted into the kind the session layer dispatches on.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// The agent is asking something of this client and expects an answer
    /// addressed to `id`.
    Request {
        id: RequestId,
        method: String,
        params: Value,
    },
    /// The agent is reporting something; no answer is expected or legal.
    Notification { method: String, params: Value },
    /// The agent's answer to a request this client sent.
    Response {
        id: RequestId,
        outcome: Result<Value, JsonRpcError>,
    },
}

/// The read half: one frame per line.
#[derive(Debug)]
pub struct JsonRpcReader<R> {
    inner: BufReader<R>,
}

impl<R: AsyncRead + Unpin> JsonRpcReader<R> {
    /// The next frame, or `None` once the stream has ended.
    ///
    /// # Errors
    ///
    /// [`WireError::Io`] if the stream fails, [`WireError::NotJson`] if a
    /// line is not JSON, [`WireError::Decode`] if it is JSON but no
    /// message, [`WireError::FrameTooLarge`] if a line
    /// runs past [`MAX_FRAME_BYTES`] without ending.
    pub async fn next_message(&mut self) -> Result<Option<JsonRpcMessage>, WireError> {
        let mut raw = Vec::new();
        loop {
            raw.clear();
            // Read through a `take` rather than to the next newline
            // outright: the limit is what stops an agent that writes no
            // terminator from being answered with an allocation the size of
            // whatever it sends.
            let read = (&mut self.inner)
                .take(MAX_FRAME_BYTES as u64)
                .read_until(b'\n', &mut raw)
                .await?;
            if read == 0 {
                return Ok(None);
            }
            if raw.last() != Some(&b'\n') {
                // Either the limit was reached mid-frame, or the stream
                // ended without one. The first is the case this refuses;
                // the second is a truncated frame, which decodes as badly
                // and is worth the same answer.
                if read >= MAX_FRAME_BYTES {
                    return Err(WireError::FrameTooLarge);
                }
            }
            let line = String::from_utf8_lossy(&raw);
            // a blank line is skipped rather than reported: it carries no
            // frame, so surfacing it as a decode failure would turn a
            // trailing newline -- which costs nothing to ignore -- into a
            // dead session
            if line.trim().is_empty() {
                continue;
            }
            return match serde_json::from_str(&line) {
                Ok(message) => Ok(Some(message)),
                Err(err) if err.is_syntax() || err.is_eof() => Err(WireError::NotJson {
                    prefix: quoted_prefix(&line),
                }),
                Err(err) => Err(err.into()),
            };
        }
    }
}

/// The write half: one line per frame, flushed immediately.
#[derive(Debug)]
pub struct JsonRpcWriter<W> {
    inner: W,
}

impl<W: AsyncWrite + Unpin> JsonRpcWriter<W> {
    /// Writes one frame and flushes it.
    ///
    /// # Errors
    ///
    /// [`WireError::Io`] if the write fails, [`WireError::Decode`] if the
    /// frame cannot be serialized.
    pub async fn write_message(&mut self, message: &JsonRpcMessage) -> Result<(), WireError> {
        // compact serialization is what keeps the transport's "no embedded
        // newline" rule true by construction: a pretty-printed frame would
        // break framing outright, and a newline inside a string field is
        // escaped by JSON itself rather than emitted raw
        let mut line = serde_json::to_string(message)?;
        line.push('\n');
        self.inner.write_all(line.as_bytes()).await?;
        // flushed per frame, not per batch: an unflushed request is one the
        // agent never sees, and every request here is one the session is
        // about to wait on
        self.inner.flush().await?;
        Ok(())
    }
}

/// The two halves of one child's stdio, constructed together and used
/// apart.
#[derive(Debug)]
pub struct JsonRpcCodec<R, W> {
    reader: JsonRpcReader<R>,
    writer: JsonRpcWriter<W>,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> JsonRpcCodec<R, W> {
    /// Wraps the child's stdout (frames in) and stdin (frames out).
    #[must_use]
    pub fn new(stdout: R, stdin: W) -> Self {
        Self {
            reader: JsonRpcReader {
                inner: BufReader::new(stdout),
            },
            writer: JsonRpcWriter { inner: stdin },
        }
    }

    /// Splits into halves that can be awaited independently.
    ///
    /// The session loop reads and writes concurrently, and a single value
    /// owning both would force each write to wait for whatever read is
    /// outstanding -- with a child that only speaks when spoken to, that is
    /// a deadlock rather than a slowdown.
    #[must_use]
    pub fn split(self) -> (JsonRpcReader<R>, JsonRpcWriter<W>) {
        (self.reader, self.writer)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// Verbatim from `docs/acp-v1-wire-capture.md`'s worked `initialize`
    /// pair.
    const INITIALIZE_REQUEST: &str = r#"{
      "jsonrpc": "2.0",
      "id": 0,
      "method": "initialize",
      "params": {
        "protocolVersion": 1,
        "clientCapabilities": {
          "fs": {
            "readTextFile": true,
            "writeTextFile": true
          },
          "terminal": true
        },
        "clientInfo": {
          "name": "my-client",
          "title": "My Client",
          "version": "1.0.0"
        }
      }
    }"#;

    const INITIALIZE_RESPONSE: &str = r#"{
      "jsonrpc": "2.0",
      "id": 0,
      "result": {
        "protocolVersion": 1,
        "agentCapabilities": {
          "loadSession": true,
          "promptCapabilities": {
            "image": true,
            "audio": true,
            "embeddedContext": true
          },
          "mcpCapabilities": {
            "http": true,
            "sse": true
          }
        },
        "agentInfo": {
          "name": "my-agent",
          "title": "My Agent",
          "version": "1.0.0"
        },
        "authMethods": []
      }
    }"#;

    /// serde_json's object map is ordered, so re-serializing a parsed
    /// `Value` puts every member of every object in one fixed order: two
    /// byte-identical canonical forms mean the two documents carry exactly
    /// the same members and the same values, with nothing dropped and
    /// nothing invented. Member order itself is not part of what JSON means,
    /// which is why it is normalized away rather than asserted on.
    fn canonical(json: &str) -> String {
        let value: Value = serde_json::from_str(json).unwrap();
        serde_json::to_string(&value).unwrap()
    }

    #[tokio::test]
    async fn the_captured_initialize_pair_round_trips_byte_for_byte() {
        let mut written = Vec::new();
        {
            let mut writer = JsonRpcWriter {
                inner: &mut written,
            };
            for captured in [INITIALIZE_REQUEST, INITIALIZE_RESPONSE] {
                let frame: JsonRpcMessage = serde_json::from_str(captured).unwrap();
                writer.write_message(&frame).await.unwrap();
            }
        }

        let mut reader = JsonRpcReader {
            inner: BufReader::new(written.as_slice()),
        };
        let mut round_tripped = Vec::new();
        while let Some(frame) = reader.next_message().await.unwrap() {
            round_tripped.push(canonical(&serde_json::to_string(&frame).unwrap()));
        }

        assert_eq!(
            round_tripped,
            vec![
                canonical(INITIALIZE_REQUEST),
                canonical(INITIALIZE_RESPONSE)
            ]
        );
    }

    #[tokio::test]
    async fn frames_are_delimited_by_newlines_and_carry_none_of_their_own() {
        let mut written = Vec::new();
        {
            let mut writer = JsonRpcWriter {
                inner: &mut written,
            };
            writer
                .write_message(&JsonRpcMessage::notification(
                    "session/update",
                    serde_json::json!({ "text": "one\ntwo\nthree" }),
                ))
                .await
                .unwrap();
            writer
                .write_message(&JsonRpcMessage::request(
                    RequestId::Num(7),
                    "initialize",
                    serde_json::json!({ "protocolVersion": 1 }),
                ))
                .await
                .unwrap();
        }

        let text = String::from_utf8(written).unwrap();
        assert_eq!(text.matches('\n').count(), 2, "two frames, two delimiters");
        assert!(text.ends_with('\n'));

        let mut reader = JsonRpcReader {
            inner: BufReader::new(text.as_bytes()),
        };
        let first = reader.next_message().await.unwrap().unwrap();
        let Incoming::Notification { method, params } = first.classify().unwrap() else {
            panic!("first frame is a notification")
        };
        assert_eq!(method, "session/update");
        assert_eq!(params["text"], "one\ntwo\nthree");
        let second = reader.next_message().await.unwrap().unwrap();
        assert!(matches!(
            second.classify().unwrap(),
            Incoming::Request {
                id: RequestId::Num(7),
                ..
            }
        ));
        assert!(reader.next_message().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_frame_that_never_ends_is_refused_instead_of_held() {
        let endless = vec![b'x'; MAX_FRAME_BYTES + 1];
        let mut reader = JsonRpcReader {
            inner: BufReader::new(endless.as_slice()),
        };
        let err = reader.next_message().await.unwrap_err();
        assert!(matches!(err, WireError::FrameTooLarge), "{err:?}");
        assert!(
            err.to_string().contains(&MAX_FRAME_BYTES.to_string()),
            "the failure names the limit it hit: {err}"
        );
    }

    #[tokio::test]
    async fn a_last_frame_with_no_newline_behind_it_is_still_read() {
        let mut reader = JsonRpcReader {
            inner: BufReader::new(
                br#"{"jsonrpc":"2.0","method":"session/update","params":{}}"#.as_slice(),
            ),
        };
        let last = reader.next_message().await.unwrap().unwrap();
        assert!(matches!(
            last.classify().unwrap(),
            Incoming::Notification { .. }
        ));
        assert!(reader.next_message().await.unwrap().is_none());
    }

    #[test]
    fn a_request_id_spans_the_schemas_whole_null_int_string_domain() {
        let string_id: JsonRpcMessage =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":"req-1","method":"initialize"}"#)
                .unwrap();
        assert_eq!(string_id.id, Some(RequestId::Str("req-1".to_string())));

        let negative: JsonRpcMessage =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":-3,"result":{}}"#).unwrap();
        assert_eq!(negative.id, Some(RequestId::Num(-3)));

        let explicit_null: JsonRpcMessage =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":null,"method":"session/cancel"}"#)
                .unwrap();
        assert!(matches!(
            explicit_null.classify().unwrap(),
            Incoming::Request { .. }
        ));

        let absent: JsonRpcMessage =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"session/update"}"#).unwrap();
        assert!(matches!(
            absent.classify().unwrap(),
            Incoming::Notification { .. }
        ));
    }

    #[test]
    fn classify_sorts_the_three_message_kinds_and_rejects_the_fourth() {
        let request = JsonRpcMessage::request(RequestId::Num(1), "session/new", Value::Null);
        assert!(matches!(
            request.classify().unwrap(),
            Incoming::Request {
                id: RequestId::Num(1),
                ..
            }
        ));

        let notification = JsonRpcMessage::notification("session/update", Value::Null);
        assert!(matches!(
            notification.classify().unwrap(),
            Incoming::Notification { .. }
        ));

        let ok =
            JsonRpcMessage::response(RequestId::Num(2), serde_json::json!({ "sessionId": "s" }));
        let Incoming::Response {
            id: RequestId::Num(2),
            outcome,
        } = ok.classify().unwrap()
        else {
            panic!("a frame with an id and a result is a response")
        };
        assert_eq!(outcome.unwrap()["sessionId"], "s");

        let failed =
            JsonRpcMessage::error_response(RequestId::Num(3), REQUEST_CANCELLED, "Cancelled");
        let Incoming::Response {
            id: RequestId::Num(3),
            outcome,
        } = failed.classify().unwrap()
        else {
            panic!("a frame with an id and an error is a response")
        };
        assert_eq!(outcome.unwrap_err().code, REQUEST_CANCELLED);

        let orphan = JsonRpcMessage {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: None,
            method: None,
            params: None,
            result: Some(Value::Null),
            error: None,
        };
        assert!(matches!(orphan.classify(), Err(WireError::UnknownFrame)));
    }

    #[tokio::test]
    async fn a_blank_line_is_skipped_and_a_broken_line_is_reported() {
        let stream = "\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\nnot json\n";
        let mut reader = JsonRpcReader {
            inner: BufReader::new(stream.as_bytes()),
        };
        assert!(matches!(
            reader
                .next_message()
                .await
                .unwrap()
                .unwrap()
                .classify()
                .unwrap(),
            Incoming::Response {
                id: RequestId::Num(1),
                ..
            }
        ));
        let err = reader.next_message().await.unwrap_err();
        assert!(matches!(err, WireError::NotJson { .. }), "{err:?}");
        assert_eq!(
            err.to_string(),
            "the agent printed something that is not part of the protocol: \"not json\""
        );
    }

    /// A long line printed by the agent is quoted only at its start, with
    /// anything that could steer the terminal taken out.
    #[tokio::test]
    async fn a_long_non_json_line_is_quoted_short_and_clean() {
        let stream = format!("\x1b]0;title\x07{}\n", "x".repeat(500));
        let mut reader = JsonRpcReader {
            inner: BufReader::new(stream.as_bytes()),
        };
        let Err(WireError::NotJson { prefix }) = reader.next_message().await else {
            panic!("expected NotJson");
        };
        assert!(
            !prefix.contains('\x1b') && !prefix.contains('\x07'),
            "{prefix:?}"
        );
        assert!(prefix.ends_with("..."), "{prefix:?}");
        assert!(
            prefix.chars().count() <= NOT_JSON_PREFIX_CHARS + 3,
            "{prefix:?}"
        );
    }
}
