//! MCP (Model Context Protocol) JSON-RPC 2.0 framing, protocol version negotiation,
//! and schema/envelope helpers for `luna mcp`.
//!
//! Primary transport framing over stdio is **newline-delimited JSON-RPC 2.0 (NDJSON)**:
//! one compact JSON object per line terminated by `\n`. For interoperability with clients
//! that emit LSP-style `Content-Length:` headers, the reader also gracefully accepts
//! `Content-Length`-framed input while always writing canonical NDJSON lines to stdout.

use std::io::{self, BufRead, Write};

use anar::json::JsonValue;
use anar::rpc::{
    INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, RequestId,
    RpcError, RpcMessage,
};

/// Default MCP protocol version advertised when the client omits or requests an unsupported version.
pub const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

/// MCP protocol versions supported by `luna mcp`.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26"];

/// Maximum allowed message payload size (64 MiB) to guard against malformed streams.
const MAX_MCP_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// Re-export JSON-RPC error codes used by the MCP server.
pub const ERR_PARSE: i64 = PARSE_ERROR;

pub const ERR_INVALID_REQUEST: i64 = INVALID_REQUEST;

pub const ERR_METHOD_NOT_FOUND: i64 = METHOD_NOT_FOUND;

pub const ERR_INVALID_PARAMS: i64 = INVALID_PARAMS;

pub const ERR_INTERNAL: i64 = INTERNAL_ERROR;

/// Negotiate the MCP protocol version against the server's supported version list.
///
/// Echoes the client's requested version when supported (`2024-11-05` or `2025-03-26`),
/// otherwise falls back to [`DEFAULT_PROTOCOL_VERSION`] (`2024-11-05`).
pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    match requested {
        Some(version) => SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .copied()
            .find(|&supported| supported == version)
            .unwrap_or(DEFAULT_PROTOCOL_VERSION),
        None => DEFAULT_PROTOCOL_VERSION,
    }
}

/// Outcome of reading and decoding one JSON-RPC message from the input stream.
#[derive(Debug, Clone)]
pub enum IncomingMessage {
    /// Successfully parsed JSON-RPC request, notification, or response.
    Message(RpcMessage),
    /// Syntactically invalid JSON payload (respond with `-32700` Parse error).
    ParseError(String),
    /// Valid JSON that does not conform to JSON-RPC 2.0 (respond with `-32600` Invalid Request).
    InvalidRequest {
        id: Option<RequestId>,
        message: String,
    },
}

/// Read one raw JSON payload from `reader`.
///
/// - Skips blank / whitespace-only lines cleanly.
/// - Primary framing: single NDJSON line.
/// - Optional fallback: if a non-empty line starts with a `Content-Length:` or
///   `Content-Type:` header (LSP-style), parses headers through the blank separator
///   and reads the exact byte length.
/// - Returns `Ok(None)` cleanly on EOF before any message data.
pub fn read_raw_message<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if trimmed.len() > MAX_MCP_MESSAGE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "MCP NDJSON message ({} bytes) exceeds maximum allowed size ({MAX_MCP_MESSAGE_BYTES} bytes)",
                        trimmed.len()
                    ),
                ));
            }
            return Ok(Some(trimmed.to_owned()));
        }
        if is_content_length_header(trimmed) || is_content_type_header(trimmed) {
            return read_content_length_framed(reader, trimmed);
        }
        // Any other non-empty line is returned as-is so the JSON parser emits a
        // proper JSON-RPC `-32700` Parse Error rather than aborting the stream.
        return Ok(Some(trimmed.to_owned()));
    }
}

fn is_content_length_header(line: &str) -> bool {
    line.split_once(':')
        .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("Content-Length"))
}

fn is_content_type_header(line: &str) -> bool {
    line.split_once(':')
        .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("Content-Type"))
}

fn parse_content_length_value(line: &str) -> io::Result<Option<usize>> {
    let Some((name, value)) = line.split_once(':') else {
        return Ok(None);
    };
    if !name.trim().eq_ignore_ascii_case("Content-Length") {
        return Ok(None);
    }
    let len = value
        .trim()
        .parse::<usize>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length header"))?;
    Ok(Some(len))
}

fn read_content_length_framed<R: BufRead>(
    reader: &mut R,
    first_header_line: &str,
) -> io::Result<Option<String>> {
    let mut content_length = parse_content_length_value(first_header_line)?;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading Content-Length headers",
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(len) = parse_content_length_value(trimmed)? {
            content_length = Some(len);
        }
    }

    let len = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;
    if len > MAX_MCP_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Content-Length {len} exceeds maximum allowed size ({MAX_MCP_MESSAGE_BYTES} bytes)"
            ),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let body = String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(body))
}

/// Read and decode one JSON-RPC 2.0 message from `reader`.
///
/// Returns `Ok(None)` on clean EOF. JSON syntax or JSON-RPC structural errors are
/// surfaced as [`IncomingMessage::ParseError`] / [`IncomingMessage::InvalidRequest`]
/// so the server loop can emit spec-compliant error responses and keep running.
pub fn read_mcp_message<R: BufRead>(reader: &mut R) -> io::Result<Option<IncomingMessage>> {
    let Some(raw) = read_raw_message(reader)? else {
        return Ok(None);
    };
    Ok(Some(decode_json_rpc(&raw)))
}

/// Decode a raw JSON string into an [`IncomingMessage`].
pub fn decode_json_rpc(raw: &str) -> IncomingMessage {
    let value = match JsonValue::parse(raw) {
        Ok(v) => v,
        Err(err) => return IncomingMessage::ParseError(err.to_string()),
    };

    let Some(_) = value.as_object() else {
        return IncomingMessage::InvalidRequest {
            id: None,
            message: "JSON-RPC payload must be a JSON object".to_owned(),
        };
    };

    // Validate `id` type when present.
    let id = if let Some(id_val) = value.get("id") {
        match RequestId::from_json(id_val) {
            Some(parsed) => Some(parsed),
            None => {
                return IncomingMessage::InvalidRequest {
                    id: None,
                    message: "JSON-RPC 'id' must be a string, integer, or null".to_owned(),
                };
            }
        }
    } else {
        None
    };

    // Validate `jsonrpc` version when present.
    if let Some(version) = value.get("jsonrpc")
        && version.as_str() != Some("2.0")
    {
        return IncomingMessage::InvalidRequest {
            id,
            message: "JSON-RPC 'jsonrpc' field must be \"2.0\"".to_owned(),
        };
    }

    // Validate `method` type when present.
    if let Some(method_val) = value.get("method")
        && method_val.as_str().is_none()
    {
        return IncomingMessage::InvalidRequest {
            id,
            message: "JSON-RPC 'method' must be a string".to_owned(),
        };
    }

    match RpcMessage::from_json(value) {
        Ok(msg) => IncomingMessage::Message(msg),
        Err(err) => IncomingMessage::InvalidRequest {
            id,
            message: err.message,
        },
    }
}

/// Write one compact NDJSON line to `writer` and flush immediately.
pub fn write_ndjson_message<W: Write>(writer: &mut W, payload: &JsonValue) -> io::Result<()> {
    let body = payload.to_json_string();
    debug_assert!(
        !body.contains('\n') && !body.contains('\r'),
        "compact JsonValue serialization must never contain unescaped newlines"
    );
    writer.write_all(body.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Write a JSON-RPC 2.0 success response as an NDJSON line.
pub fn send_response<W: Write>(writer: &mut W, id: RequestId, result: JsonValue) -> io::Result<()> {
    write_ndjson_message(writer, &RpcMessage::ok_response(id, result))
}

/// Write a JSON-RPC 2.0 error response as an NDJSON line.
pub fn send_error<W: Write>(
    writer: &mut W,
    id: RequestId,
    code: i64,
    message: impl Into<String>,
) -> io::Result<()> {
    write_ndjson_message(
        writer,
        &RpcMessage::error_response(id, RpcError::new(code, message)),
    )
}

/// Write a JSON-RPC 2.0 error response with optional structured `data`.
pub fn send_error_with_data<W: Write>(
    writer: &mut W,
    id: RequestId,
    code: i64,
    message: impl Into<String>,
    data: JsonValue,
) -> io::Result<()> {
    let mut err = RpcError::new(code, message);
    err.data = Some(data);
    write_ndjson_message(writer, &RpcMessage::error_response(id, err))
}

/// Build the MCP `initialize` result payload.
pub fn initialize_result(protocol_version: &str, server_version: &str) -> JsonValue {
    JsonValue::object([
        ("protocolVersion", JsonValue::from(protocol_version)),
        (
            "capabilities",
            JsonValue::object([(
                "tools",
                JsonValue::object([("listChanged", JsonValue::Bool(false))]),
            )]),
        ),
        (
            "serverInfo",
            JsonValue::object([
                ("name", JsonValue::from("luna")),
                ("version", JsonValue::from(server_version)),
            ]),
        ),
    ])
}

/// Wrap a tool's structured JSON payload into the standard MCP `tools/call` result envelope:
/// `{ content: [{ type: "text", text: "<json>" }], structuredContent: <json>, isError: <bool> }`.
pub fn tool_call_result(payload: JsonValue, is_error: bool) -> JsonValue {
    let text = payload.to_json_string();
    JsonValue::object([
        (
            "content",
            JsonValue::array([JsonValue::object([
                ("type", JsonValue::from("text")),
                ("text", JsonValue::from(text)),
            ])]),
        ),
        ("structuredContent", payload),
        ("isError", JsonValue::Bool(is_error)),
    ])
}

/// Build an MCP `tools/call` error envelope (`isError: true`) carrying structured error details.
pub fn tool_error_result(
    code: &str,
    message: impl Into<String>,
    details: Option<JsonValue>,
) -> JsonValue {
    let mut err_fields = vec![
        ("code", JsonValue::from(code)),
        ("message", JsonValue::from(message.into())),
    ];
    if let Some(d) = details {
        err_fields.push(("details", d));
    }
    let payload = JsonValue::object([
        ("ok", JsonValue::Bool(false)),
        ("error", JsonValue::object(err_fields)),
    ]);
    tool_call_result(payload, true)
}

/// Declarative MCP tool specification returned by `tools/list`.
#[derive(Debug, Clone)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: JsonValue,
}

impl ToolDefinition {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("name", JsonValue::from(self.name)),
            ("description", JsonValue::from(self.description)),
            ("inputSchema", self.input_schema.clone()),
        ])
    }
}

// ---------- JSON Schema builder helpers ----------

pub fn schema_string(description: &str) -> JsonValue {
    JsonValue::object([
        ("type", JsonValue::from("string")),
        ("description", JsonValue::from(description)),
    ])
}

pub fn schema_string_enum(description: &str, values: &[&str]) -> JsonValue {
    JsonValue::object([
        ("type", JsonValue::from("string")),
        ("description", JsonValue::from(description)),
        (
            "enum",
            JsonValue::array(values.iter().copied().map(JsonValue::from)),
        ),
    ])
}

pub fn schema_integer(description: &str, minimum: Option<i64>) -> JsonValue {
    let mut fields = vec![
        ("type", JsonValue::from("integer")),
        ("description", JsonValue::from(description)),
    ];
    if let Some(min) = minimum {
        fields.push(("minimum", JsonValue::Int(min)));
    }
    JsonValue::object(fields)
}

pub fn schema_boolean(description: &str) -> JsonValue {
    JsonValue::object([
        ("type", JsonValue::from("boolean")),
        ("description", JsonValue::from(description)),
    ])
}

/// Schema for virtual file overlays: either a JSON object `{ "path": "content" }`
/// or an array `[{ "path": "...", "content": "..." }]`.
pub fn schema_overlays() -> JsonValue {
    JsonValue::object([
        (
            "description",
            JsonValue::from(
                "Optional in-memory file overlays applied without mutating disk (object mapping path -> source, or array of {path, content})",
            ),
        ),
        (
            "oneOf",
            JsonValue::array([
                JsonValue::object([
                    ("type", JsonValue::from("object")),
                    (
                        "additionalProperties",
                        JsonValue::object([("type", JsonValue::from("string"))]),
                    ),
                ]),
                JsonValue::object([
                    ("type", JsonValue::from("array")),
                    (
                        "items",
                        JsonValue::object([
                            ("type", JsonValue::from("object")),
                            (
                                "properties",
                                JsonValue::object([
                                    (
                                        "path",
                                        JsonValue::object([("type", JsonValue::from("string"))]),
                                    ),
                                    (
                                        "content",
                                        JsonValue::object([("type", JsonValue::from("string"))]),
                                    ),
                                ]),
                            ),
                            (
                                "required",
                                JsonValue::array([
                                    JsonValue::from("path"),
                                    JsonValue::from("content"),
                                ]),
                            ),
                            ("additionalProperties", JsonValue::Bool(false)),
                        ]),
                    ),
                ]),
            ]),
        ),
    ])
}

pub fn schema_object(properties: Vec<(&str, JsonValue)>, required: &[&str]) -> JsonValue {
    let mut fields = vec![
        ("type", JsonValue::from("object")),
        ("properties", JsonValue::object(properties)),
        ("additionalProperties", JsonValue::Bool(false)),
    ];
    if !required.is_empty() {
        fields.push((
            "required",
            JsonValue::array(required.iter().copied().map(JsonValue::from)),
        ));
    }
    JsonValue::object(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn negotiates_supported_and_fallback_protocol_versions() {
        assert_eq!(negotiate_protocol_version(Some("2024-11-05")), "2024-11-05");
        assert_eq!(negotiate_protocol_version(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate_protocol_version(Some("2020-01-01")), "2024-11-05");
        assert_eq!(negotiate_protocol_version(None), "2024-11-05");
    }

    #[test]
    fn reads_ndjson_with_blank_lines_and_eof() {
        let input = "\n  \r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
        let mut cursor = Cursor::new(input.as_bytes());

        match read_mcp_message(&mut cursor).unwrap().unwrap() {
            IncomingMessage::Message(RpcMessage::Request { id, method, .. }) => {
                assert_eq!(id, RequestId::Int(1));
                assert_eq!(method, "ping");
            }
            other => panic!("unexpected first message: {other:?}"),
        }

        match read_mcp_message(&mut cursor).unwrap().unwrap() {
            IncomingMessage::Message(RpcMessage::Notification { method, .. }) => {
                assert_eq!(method, "notifications/initialized");
            }
            other => panic!("unexpected second message: {other:?}"),
        }

        assert!(read_mcp_message(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn accepts_content_length_fallback_framing() {
        let body = r#"{"jsonrpc":"2.0","id":"req-1","method":"ping"}"#;
        let framed = format!(
            "Content-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
            body.len(),
            body
        );
        let mut cursor = Cursor::new(framed.as_bytes());
        match read_mcp_message(&mut cursor).unwrap().unwrap() {
            IncomingMessage::Message(RpcMessage::Request { id, method, .. }) => {
                assert_eq!(id, RequestId::Str("req-1".to_owned()));
                assert_eq!(method, "ping");
            }
            other => panic!("unexpected Content-Length message: {other:?}"),
        }
        assert!(read_mcp_message(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn reports_parse_error_and_invalid_request_without_crashing_stream() {
        let input = "{not valid json\n{\"jsonrpc\":\"1.0\",\"id\":7,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}\n";
        let mut cursor = Cursor::new(input.as_bytes());

        assert!(matches!(
            read_mcp_message(&mut cursor).unwrap().unwrap(),
            IncomingMessage::ParseError(_)
        ));
        assert!(matches!(
            read_mcp_message(&mut cursor).unwrap().unwrap(),
            IncomingMessage::InvalidRequest {
                id: Some(RequestId::Int(7)),
                ..
            }
        ));
        assert!(matches!(
            read_mcp_message(&mut cursor).unwrap().unwrap(),
            IncomingMessage::Message(RpcMessage::Request {
                id: RequestId::Int(8),
                ..
            })
        ));
    }

    #[test]
    fn writes_single_line_ndjson_responses_without_headers() {
        let mut buf = Vec::new();
        let payload = tool_call_result(
            JsonValue::object([("line", JsonValue::from("a\nb\rc"))]),
            false,
        );
        send_response(&mut buf, RequestId::Int(42), payload).unwrap();
        let output = String::from_utf8(buf).unwrap();
        assert!(output.ends_with('\n'));
        assert!(!output.contains("Content-Length"));
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 1);
        let reparsed = JsonValue::parse(lines[0]).unwrap();
        assert_eq!(reparsed.get_str("jsonrpc"), Some("2.0"));
        assert_eq!(reparsed.get_i64("id"), Some(42));
        let res = reparsed.get("result").unwrap();
        assert_eq!(res.get_bool("isError"), Some(false));
        assert!(res.get("structuredContent").is_some());
        assert_eq!(
            res.get("content")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .and_then(|item| item.get_str("type")),
            Some("text")
        );
    }

    #[test]
    fn initialize_result_matches_mcp_spec_shape() {
        let init = initialize_result("2025-03-26", "0.1.0");
        assert_eq!(init.get_str("protocolVersion"), Some("2025-03-26"));
        assert_eq!(
            init.get("serverInfo").and_then(|s| s.get_str("name")),
            Some("luna")
        );
        assert_eq!(
            init.get("capabilities")
                .and_then(|c| c.get("tools"))
                .and_then(|t| t.get_bool("listChanged")),
            Some(false)
        );
    }
}
