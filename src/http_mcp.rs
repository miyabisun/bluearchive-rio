//! Local Streamable HTTP MCP server (`127.0.0.1` only, `POST /mcp`, JSON-RPC 2.0).
//!
//! Embedded in the running Rio GUI process so agents can inspect the captured Blue Archive
//! window state, recognition output, overlay marks, and on-demand screenshots. Designed with
//! a modular `ToolProvider` / `McpRouter` boundary so follow-up tasks (such as GPUI UI
//! inspection and control) can register additional tool groups without changing the HTTP
//! transport or security layer.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::{Map, Value, json};

use crate::{
    app,
    live::{
        ImageOutputFormat, LiveState, ScreenshotTarget, base64_encode, composite_overlay,
        default_screenshot_dir, encode_image, now_epoch_ms, save_temp_screenshot, screen_json,
        status_label,
    },
};

/// Default loopback TCP port for Rio's embedded Streamable HTTP MCP server.
pub const DEFAULT_PORT: u16 = 4732;
/// Environment variable that overrides the HTTP MCP port (`0` for ephemeral, `off` to disable).
pub const PORT_ENV: &str = "RIO_MCP_PORT";
/// Maximum accepted HTTP request body size (256 KiB).
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// Maximum accepted HTTP request header section size (16 KiB).
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Maximum number of HTTP headers accepted on a single request.
pub const MAX_HEADERS: usize = 64;
/// Maximum concurrent in-flight HTTP MCP requests.
const MAX_CONCURRENT_REQUESTS: usize = 16;
/// Socket read/write timeout for a single HTTP request.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Supported MCP protocol versions; the newest is used when the client asks for another.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC 2.0 error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Minimum and maximum allowed `max_width` resize parameter for `capture_screenshot`.
const MIN_RESIZE_WIDTH: u32 = 64;
const MAX_RESIZE_WIDTH: u32 = 7680;

/// Port configuration resolved from `RIO_MCP_PORT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortConfig {
    Disabled,
    Port(u16),
}

impl PortConfig {
    /// Parses a port configuration value:
    /// - `None` or empty -> `Port(DEFAULT_PORT)`
    /// - `"off"`, `"false"`, `"none"`, `"disabled"` (case-insensitive) -> `Disabled`
    /// - `"0"`..=`"65535"` -> `Port(port)` (`0` asks the OS for an ephemeral port)
    /// - Anything else -> `Err(reason)`
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Port(DEFAULT_PORT));
        };
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("disabled")
        {
            return Ok(Self::Disabled);
        }
        trimmed
            .parse::<u16>()
            .map(Self::Port)
            .map_err(|_| format!("invalid {PORT_ENV} value: {trimmed:?}"))
    }

    /// Reads `RIO_MCP_PORT` from the process environment. On invalid values, logs to stderr
    /// and disables the HTTP server safely so the GUI still launches.
    pub fn from_env() -> Self {
        let raw = std::env::var(PORT_ENV).ok();
        match Self::parse(raw.as_deref()) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("[rio-mcp] {err}; disabling local HTTP MCP server");
                Self::Disabled
            }
        }
    }
}

/// Result returned by an MCP tool invocation.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content: Vec<Value>,
    pub is_error: bool,
}

impl ToolOutput {
    /// Returns a successful tool result carrying JSON serialized as MCP text content.
    pub fn json(value: Value) -> Self {
        Self {
            content: vec![json!({ "type": "text", "text": value.to_string() })],
            is_error: false,
        }
    }

    /// Returns an error tool result carrying JSON serialized as MCP text content.
    pub fn error_json(value: Value) -> Self {
        Self {
            content: vec![json!({ "type": "text", "text": value.to_string() })],
            is_error: true,
        }
    }

    /// Returns a successful tool result with an MCP image content block plus metadata text.
    pub fn image_with_meta(mime_type: &str, data_base64: String, meta: Value) -> Self {
        Self {
            content: vec![
                json!({
                    "type": "image",
                    "data": data_base64,
                    "mimeType": mime_type,
                }),
                json!({
                    "type": "text",
                    "text": meta.to_string(),
                }),
            ],
            is_error: false,
        }
    }
}

/// Extensible group of MCP tools mounted on `McpRouter`.
pub trait ToolProvider: Send + Sync {
    fn list_tools(&self) -> Vec<Value>;
    fn call_tool(&self, name: &str, arguments: &Map<String, Value>) -> Option<ToolOutput>;
}

/// JSON-RPC / MCP request router aggregating one or more `ToolProvider` instances.
#[derive(Default)]
pub struct McpRouter {
    providers: Vec<Arc<dyn ToolProvider>>,
}

impl McpRouter {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_provider(mut self, provider: Arc<dyn ToolProvider>) -> Self {
        self.providers.push(provider);
        self
    }

    /// Handles a validated HTTP request targeting this MCP server.
    pub fn handle_http(&self, req: &HttpRequest) -> HttpResponse {
        if let Some(rejection) = validate_http_headers(&req.method, &req.path, &req.headers) {
            return rejection;
        }
        self.handle_json_rpc(&req.body)
    }

    /// Dispatches a single JSON-RPC 2.0 payload for `POST /mcp`.
    pub fn handle_json_rpc(&self, body: &[u8]) -> HttpResponse {
        let Ok(message) = serde_json::from_slice::<Value>(body) else {
            return json_rpc_response(
                400,
                "Bad Request",
                &Value::Null,
                Err((PARSE_ERROR, "Parse error".to_owned())),
            );
        };
        let Some(obj) = message.as_object() else {
            return json_rpc_response(
                400,
                "Bad Request",
                &Value::Null,
                Err((INVALID_REQUEST, "Invalid Request".to_owned())),
            );
        };
        let id = obj.get("id");
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            let is_response = obj.contains_key("result") || obj.contains_key("error");
            if is_response {
                return HttpResponse::empty(202, "Accepted");
            }
            return json_rpc_response(
                400,
                "Bad Request",
                id.unwrap_or(&Value::Null),
                Err((INVALID_REQUEST, "Invalid Request".to_owned())),
            );
        };
        let Some(id) = id else {
            // Notification (e.g. `notifications/initialized`): accepted with no JSON body.
            return HttpResponse::empty(202, "Accepted");
        };
        let params = obj.get("params").unwrap_or(&Value::Null);
        let outcome = match method {
            "initialize" => Ok(self.initialize(params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.list_tools() })),
            "tools/call" => self.call_tool(params),
            _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method}"))),
        };
        json_rpc_response(200, "OK", id, outcome)
    }

    fn initialize(&self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = asked
            .filter(|v| VERSIONS.contains(v))
            .unwrap_or(VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "bluearchive-rio",
                "version": app::VERSION,
            },
            "instructions": "実行中の Rio からブルーアーカイブのウィンドウ捕捉状態・認識結果・オーバーレイマーク一覧・スクリーンショットを取得し、さらに Rio 本体の画面状態把握、タブ切替・設定変更、一時停止、対戦編成選択、編成登録・編集・削除・編成NG・Tier 設定をライブ反映できます。",
        })
    }

    fn list_tools(&self) -> Vec<Value> {
        let mut all = Vec::new();
        for provider in &self.providers {
            all.extend(provider.list_tools());
        }
        all
    }

    fn call_tool(&self, params: &Value) -> Result<Value, (i64, String)> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err((
                INVALID_PARAMS,
                "tools/call needs the tool's name".to_owned(),
            ));
        };
        let empty = Map::new();
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err((
                    INVALID_PARAMS,
                    "tools/call arguments must be an object".to_owned(),
                ));
            }
        };
        for provider in &self.providers {
            if let Some(output) = provider.call_tool(name, arguments) {
                return Ok(json!({
                    "content": output.content,
                    "isError": output.is_error,
                }));
            }
        }
        Err((INVALID_PARAMS, format!("Unknown tool: {name}")))
    }
}

/// Built-in MCP tools backed by `LiveState`: `get_game_state` and `capture_screenshot`.
pub struct LiveTools {
    live: LiveState,
    screenshot_dir: PathBuf,
}

impl LiveTools {
    pub fn new(live: LiveState) -> Self {
        Self {
            live,
            screenshot_dir: default_screenshot_dir(),
        }
    }

    /// Overrides the temp directory used for `output: "file"` (intended for tests).
    #[must_use]
    pub fn with_screenshot_dir(mut self, dir: PathBuf) -> Self {
        self.screenshot_dir = dir;
        self
    }

    fn get_game_state(&self) -> ToolOutput {
        ToolOutput::json(self.live.state_json())
    }

    fn capture_screenshot(&self, args: &Map<String, Value>) -> ToolOutput {
        let target = match args.get("target") {
            None | Some(Value::Null) => ScreenshotTarget::Game,
            Some(Value::String(s)) => match ScreenshotTarget::parse(s) {
                Some(t) => t,
                None => {
                    return ToolOutput::error_json(json!({
                        "error": "invalid_target",
                        "message": "target は \"game\" / \"overlay\" / \"window\" のいずれかを指定してください",
                    }));
                }
            },
            Some(_) => {
                return ToolOutput::error_json(json!({
                    "error": "invalid_target",
                    "message": "target は文字列（\"game\" / \"overlay\" / \"window\"）で指定してください",
                }));
            }
        };

        let output_mode = match args.get("output") {
            None | Some(Value::Null) => OutputMode::Inline,
            Some(Value::String(s)) => match OutputMode::parse(s) {
                Some(mode) => mode,
                None => {
                    return ToolOutput::error_json(json!({
                        "error": "invalid_output",
                        "message": "output は \"inline\" / \"file\" のいずれかを指定してください",
                    }));
                }
            },
            Some(_) => {
                return ToolOutput::error_json(json!({
                    "error": "invalid_output",
                    "message": "output は文字列（\"inline\" / \"file\"）で指定してください",
                }));
            }
        };

        let format = match args.get("format") {
            None | Some(Value::Null) => ImageOutputFormat::Png,
            Some(Value::String(s)) => match ImageOutputFormat::parse(s) {
                Some(fmt) => fmt,
                None => {
                    return ToolOutput::error_json(json!({
                        "error": "invalid_format",
                        "message": "format は \"png\" / \"jpeg\" のいずれかを指定してください",
                    }));
                }
            },
            Some(_) => {
                return ToolOutput::error_json(json!({
                    "error": "invalid_format",
                    "message": "format は文字列（\"png\" / \"jpeg\"）で指定してください",
                }));
            }
        };

        let max_width = match args.get("max_width") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let parsed = v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|&w| (MIN_RESIZE_WIDTH..=MAX_RESIZE_WIDTH).contains(&w));
                let Some(width) = parsed else {
                    return ToolOutput::error_json(json!({
                        "error": "invalid_max_width",
                        "message": format!(
                            "max_width は {MIN_RESIZE_WIDTH}〜{MAX_RESIZE_WIDTH} の整数で指定してください"
                        ),
                    }));
                };
                Some(width)
            }
        };

        let obs = self.live.snapshot();
        let (status_str, status_detail) = status_label(&obs.status);

        let image = match target {
            ScreenshotTarget::Game => match self.live.capture_game_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    return ToolOutput::error_json(json!({
                        "error": "no_game_frame",
                        "status": status_str,
                        "status_detail": status_detail,
                        "message": "ブルーアーカイブのフレームがありません（ゲーム未起動、または捕捉待機中です）",
                    }));
                }
                Err(detail) => {
                    return ToolOutput::error_json(json!({
                        "error": "capture_failed",
                        "status": status_str,
                        "message": detail,
                    }));
                }
            },
            ScreenshotTarget::Overlay => match self.live.capture_game_frame() {
                Ok(Some(frame)) => {
                    let composited = composite_overlay(&frame, &obs.marks);
                    drop(frame);
                    composited
                }
                Ok(None) => {
                    return ToolOutput::error_json(json!({
                        "error": "no_game_frame",
                        "status": status_str,
                        "status_detail": status_detail,
                        "message": "オーバーレイ合成元のゲームフレームがありません（ゲーム未起動、または捕捉待機中です）",
                    }));
                }
                Err(detail) => {
                    return ToolOutput::error_json(json!({
                        "error": "capture_failed",
                        "status": status_str,
                        "message": detail,
                    }));
                }
            },
            ScreenshotTarget::Window => match self.live.capture_rio_window() {
                Ok(frame) => frame,
                Err(err) => {
                    return ToolOutput::error_json(json!({
                        "error": err.code(),
                        "status": status_str,
                        "message": err.message(),
                    }));
                }
            },
        };

        let encoded = match encode_image(image, format, max_width) {
            Ok(encoded) => encoded,
            Err(message) => {
                return ToolOutput::error_json(json!({
                    "error": "encode_failed",
                    "message": message,
                }));
            }
        };

        let captured_epoch_ms = now_epoch_ms();
        let byte_len = encoded.bytes.len();
        let mark_count = match target {
            ScreenshotTarget::Overlay => obs.marks.len(),
            ScreenshotTarget::Game | ScreenshotTarget::Window => 0,
        };

        match output_mode {
            OutputMode::Inline => {
                let data_base64 = base64_encode(&encoded.bytes);
                drop(encoded.bytes);
                let meta = json!({
                    "target": target.as_str(),
                    "output": "inline",
                    "format": encoded.format.as_str(),
                    "mime_type": encoded.format.mime_type(),
                    "width": encoded.width,
                    "height": encoded.height,
                    "original_width": encoded.original_width,
                    "original_height": encoded.original_height,
                    "bytes": byte_len,
                    "status": status_str,
                    "screen": screen_json(obs.screen),
                    "mark_count": mark_count,
                    "captured_epoch_ms": captured_epoch_ms,
                });
                ToolOutput::image_with_meta(encoded.format.mime_type(), data_base64, meta)
            }
            OutputMode::File => {
                let saved = save_temp_screenshot(
                    &self.screenshot_dir,
                    target,
                    encoded.format,
                    &encoded.bytes,
                );
                drop(encoded.bytes);
                match saved {
                    Ok(path) => ToolOutput::json(json!({
                        "target": target.as_str(),
                        "output": "file",
                        "path": path.to_string_lossy(),
                        "format": encoded.format.as_str(),
                        "mime_type": encoded.format.mime_type(),
                        "width": encoded.width,
                        "height": encoded.height,
                        "original_width": encoded.original_width,
                        "original_height": encoded.original_height,
                        "bytes": byte_len,
                        "status": status_str,
                        "screen": screen_json(obs.screen),
                        "mark_count": mark_count,
                        "captured_epoch_ms": captured_epoch_ms,
                    })),
                    Err(message) => ToolOutput::error_json(json!({
                        "error": "save_failed",
                        "message": message,
                    })),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Inline,
    File,
}

impl OutputMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "inline" => Some(Self::Inline),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

impl ToolProvider for LiveTools {
    fn list_tools(&self) -> Vec<Value> {
        vec![
            json!({
                "name": "get_game_state",
                "description": "実行中の Rio が観測しているブルーアーカイブのウィンドウ状態（座標・サイズ・前面状態・捕捉方式）、認識中の画面・対戦相手・選択中編成、オーバーレイマーク一覧、認識診断情報を構造化 JSON で返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
            json!({
                "name": "capture_screenshot",
                "description": "実行中のブルーアーカイブ生画面（\"game\"）、オーバーレイマーク合成済みゲーム画面（\"overlay\"）、または Rio 本体ウィンドウ（\"window\"）のスクリーンショットをオンデマンドで取得する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "target": {
                            "type": "string",
                            "enum": ["game", "overlay", "window"],
                            "description": "撮影対象。\"game\": ゲーム生画面（既定）、\"overlay\": 生画面へ現在のオーバーレイマークを合成、\"window\": Rio 本体ウィンドウ",
                        },
                        "output": {
                            "type": "string",
                            "enum": ["inline", "file"],
                            "description": "返却形式。\"inline\": MCP image (base64) とメタ情報（既定）、\"file\": システム一時フォルダへ保存し絶対パスを返す",
                        },
                        "format": {
                            "type": "string",
                            "enum": ["png", "jpeg"],
                            "description": "画像フォーマット（既定 \"png\"）",
                        },
                        "max_width": {
                            "type": "integer",
                            "minimum": MIN_RESIZE_WIDTH,
                            "maximum": MAX_RESIZE_WIDTH,
                            "description": "指定時はこの幅以下へアスペクト比を維持して縮小する",
                        },
                    },
                },
            }),
        ]
    }

    fn call_tool(&self, name: &str, arguments: &Map<String, Value>) -> Option<ToolOutput> {
        match name {
            "get_game_state" => Some(self.get_game_state()),
            "capture_screenshot" => Some(self.capture_screenshot(arguments)),
            _ => None,
        }
    }
}

/// Parsed HTTP/1.1 request.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Serialized HTTP/1.1 response.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub extra_headers: Vec<(&'static str, String)>,
    pub content_type: Option<&'static str>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    fn empty(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            extra_headers: Vec::new(),
            content_type: None,
            body: Vec::new(),
        }
    }

    fn json_value(status: u16, reason: &'static str, value: Value) -> Self {
        Self {
            status,
            reason,
            extra_headers: Vec::new(),
            content_type: Some("application/json; charset=utf-8"),
            body: value.to_string().into_bytes(),
        }
    }

    fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.extra_headers.push((name, value.into()));
        self
    }

    fn write_to(&self, stream: &mut impl Write) -> std::io::Result<()> {
        write!(stream, "HTTP/1.1 {} {}\r\n", self.status, self.reason)?;
        if let Some(ct) = self.content_type {
            write!(stream, "Content-Type: {ct}\r\n")?;
        }
        for (name, value) in &self.extra_headers {
            write!(stream, "{name}: {value}\r\n")?;
        }
        write!(
            stream,
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            self.body.len()
        )?;
        if !self.body.is_empty() {
            stream.write_all(&self.body)?;
        }
        stream.flush()
    }
}

fn json_rpc_response(
    status: u16,
    reason: &'static str,
    id: &Value,
    outcome: Result<Value, (i64, String)>,
) -> HttpResponse {
    let body = match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }),
    };
    HttpResponse::json_value(status, reason, body)
}

/// Allows only `http://127.0.0.1[:port]` and `http://localhost[:port]` browser origins.
pub fn origin_allowed(origin: &str) -> bool {
    let Some(host_port) = origin.strip_prefix("http://") else {
        return false;
    };
    host_port_is_loopback(host_port)
}

/// Allows only `127.0.0.1[:port]` and `localhost[:port]` `Host` headers (DNS rebinding guard).
pub fn host_allowed(host: &str) -> bool {
    host_port_is_loopback(host.trim())
}

fn host_port_is_loopback(host_port: &str) -> bool {
    let (host, port) = match host_port.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (host_port, None),
    };
    if !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1") {
        return false;
    }
    match port {
        None => true,
        Some(p) => {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
        }
    }
}

fn is_json_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn validate_http_headers(
    method: &str,
    path: &str,
    headers: &HashMap<String, String>,
) -> Option<HttpResponse> {
    if path != "/mcp" {
        return Some(HttpResponse::json_value(
            404,
            "Not Found",
            json!({ "error": "not_found", "message": "only POST /mcp is served" }),
        ));
    }
    if method != "POST" {
        return Some(
            HttpResponse::json_value(
                405,
                "Method Not Allowed",
                json!({ "error": "method_not_allowed", "message": "use POST /mcp" }),
            )
            .with_header("Allow", "POST"),
        );
    }
    if let Some(origin) = headers.get("origin")
        && !origin_allowed(origin)
    {
        return Some(HttpResponse::json_value(
            403,
            "Forbidden",
            json!({
                "error": "foreign_origin",
                "message": "cross-origin browser requests are forbidden",
            }),
        ));
    }
    if let Some(host) = headers.get("host")
        && !host_allowed(host)
    {
        return Some(HttpResponse::json_value(
            403,
            "Forbidden",
            json!({
                "error": "foreign_host",
                "message": "non-loopback Host header is forbidden",
            }),
        ));
    }
    let has_json = headers
        .get("content-type")
        .is_some_and(|ct| is_json_content_type(ct));
    if !has_json {
        return Some(HttpResponse::json_value(
            415,
            "Unsupported Media Type",
            json!({
                "error": "unsupported_media_type",
                "message": "Content-Type must be application/json",
            }),
        ));
    }
    None
}

/// Handle to a running background local HTTP MCP server thread; stops cleanly on drop.
pub struct ServerHandle {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// Local loopback address the server is listening on (useful when port `0` is bound).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Signals the accept loop to stop and waits for the listener thread to exit.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Connect once to wake a blocking `TcpListener::accept` immediately.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Binds `127.0.0.1:<port>` and starts serving Streamable HTTP MCP requests on a background
/// thread. Returns `Ok(None)` when `PortConfig::Disabled`.
pub fn start(port: PortConfig, router: Arc<McpRouter>) -> Result<Option<ServerHandle>, String> {
    let PortConfig::Port(port) = port else {
        return Ok(None);
    };
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|err| format!("127.0.0.1:{port} のバインドに失敗しました: {err}"))?;
    let addr = listener
        .local_addr()
        .map_err(|err| format!("ローカルアドレスの取得に失敗しました: {err}"))?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_loop = Arc::clone(&shutdown);
    let active = Arc::new(AtomicUsize::new(0));

    let thread = thread::Builder::new()
        .name("rio-http-mcp".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                if shutdown_loop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = incoming else {
                    continue;
                };
                if shutdown_loop.load(Ordering::SeqCst) {
                    break;
                }
                let current = active.fetch_add(1, Ordering::AcqRel);
                if current >= MAX_CONCURRENT_REQUESTS {
                    active.fetch_sub(1, Ordering::AcqRel);
                    let mut stream = stream;
                    let _ = HttpResponse::json_value(
                        503,
                        "Service Unavailable",
                        json!({ "error": "busy", "message": "too many concurrent requests" }),
                    )
                    .write_to(&mut stream);
                    continue;
                }
                let router = Arc::clone(&router);
                let active_guard = Arc::clone(&active);
                let _ = thread::Builder::new()
                    .name("rio-http-mcp-req".to_owned())
                    .spawn(move || {
                        struct ActiveGuard(Arc<AtomicUsize>);
                        impl Drop for ActiveGuard {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        let _guard = ActiveGuard(active_guard);
                        serve_connection(stream, &router);
                    });
            }
        })
        .map_err(|err| format!("HTTP MCP スレッドの起動に失敗しました: {err}"))?;

    Ok(Some(ServerHandle {
        addr,
        shutdown,
        thread: Some(thread),
    }))
}

/// Starts Rio's default live HTTP MCP server using `RIO_MCP_PORT`.
/// Bind failures are logged to stderr and return `None` so the GUI never crashes.
pub fn start_live_default(live: LiveState) -> Option<ServerHandle> {
    let config = PortConfig::from_env();
    let router = Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live))));
    match start(config, router) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("[rio-mcp] {err}");
            None
        }
    }
}

/// Starts Rio's full local HTTP MCP server (`LiveTools` + `UiTools`) using `RIO_MCP_PORT`.
/// Bind failures are logged to stderr and return `None` so the GUI never crashes.
pub fn start_app_default(live: LiveState, ui_bridge: crate::ui::UiBridge) -> Option<ServerHandle> {
    let config = PortConfig::from_env();
    let router = Arc::new(
        McpRouter::new()
            .with_provider(Arc::new(LiveTools::new(live)))
            .with_provider(Arc::new(crate::ui::UiTools::new(ui_bridge))),
    );
    match start(config, router) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("[rio-mcp] {err}");
            None
        }
    }
}

fn serve_connection(stream: TcpStream, router: &McpRouter) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let response = match read_http_request(&mut reader) {
        Ok(req) => router.handle_http(&req),
        Err(err_response) => err_response,
    };
    let _ = response.write_to(&mut writer);
}

fn read_line_limited(reader: &mut impl BufRead, max_bytes: usize) -> Result<String, HttpResponse> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "read_failed", "message": "failed to read HTTP request" }),
            )
        })?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                return Err(HttpResponse::json_value(
                    431,
                    "Request Header Fields Too Large",
                    json!({ "error": "headers_too_large", "message": "HTTP header size limit exceeded" }),
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let take = available.len();
        if buf.len() + take > max_bytes {
            return Err(HttpResponse::json_value(
                431,
                "Request Header Fields Too Large",
                json!({ "error": "headers_too_large", "message": "HTTP header size limit exceeded" }),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(take);
    }
    String::from_utf8(buf).map_err(|_| {
        HttpResponse::json_value(
            400,
            "Bad Request",
            json!({ "error": "invalid_utf8", "message": "HTTP headers must be valid UTF-8" }),
        )
    })
}

fn read_http_request(reader: &mut impl BufRead) -> Result<HttpRequest, HttpResponse> {
    let mut header_bytes = 0usize;
    let request_line = read_line_limited(reader, MAX_HEADER_BYTES)?;
    header_bytes += request_line.len();
    let trimmed_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed_line.split_whitespace();
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpResponse::json_value(
            400,
            "Bad Request",
            json!({ "error": "bad_request_line", "message": "malformed HTTP request line" }),
        ));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(HttpResponse::json_value(
            505,
            "HTTP Version Not Supported",
            json!({ "error": "unsupported_http_version", "message": "HTTP/1.x required" }),
        ));
    }

    let mut headers = HashMap::new();
    let mut count = 0usize;
    loop {
        let remaining = MAX_HEADER_BYTES.saturating_sub(header_bytes);
        let line = read_line_limited(reader, remaining.max(2))?;
        header_bytes += line.len();
        if header_bytes > MAX_HEADER_BYTES {
            return Err(HttpResponse::json_value(
                431,
                "Request Header Fields Too Large",
                json!({ "error": "headers_too_large", "message": "HTTP header size limit exceeded" }),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        count += 1;
        if count > MAX_HEADERS {
            return Err(HttpResponse::json_value(
                431,
                "Request Header Fields Too Large",
                json!({ "error": "too_many_headers", "message": "too many HTTP headers" }),
            ));
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            return Err(HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "bad_header", "message": "malformed HTTP header" }),
            ));
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
    }

    // Reject path, method, Origin, Host, and Content-Type mismatches before reading the body.
    if let Some(rejection) = validate_http_headers(method, target, &headers) {
        return Err(rejection);
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|te| te.to_ascii_lowercase().contains("chunked"));
    let body = if is_chunked {
        read_chunked_body(reader)?
    } else if let Some(cl) = headers.get("content-length") {
        let len = cl.parse::<usize>().map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "bad_content_length", "message": "invalid Content-Length" }),
            )
        })?;
        if len > MAX_BODY_BYTES {
            return Err(HttpResponse::json_value(
                413,
                "Payload Too Large",
                json!({
                    "error": "payload_too_large",
                    "message": format!("request body exceeds {MAX_BODY_BYTES} bytes"),
                }),
            ));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "incomplete_body", "message": "unexpected EOF reading body" }),
            )
        })?;
        buf
    } else {
        return Err(HttpResponse::json_value(
            411,
            "Length Required",
            json!({ "error": "length_required", "message": "Content-Length header is required" }),
        ));
    };

    Ok(HttpRequest {
        method: method.to_owned(),
        path: target.to_owned(),
        headers,
        body,
    })
}

fn read_chunked_body(reader: &mut impl BufRead) -> Result<Vec<u8>, HttpResponse> {
    let mut body = Vec::new();
    loop {
        let size_line = read_line_limited(reader, 128)?;
        let size_hex = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_hex, 16).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "bad_chunk", "message": "invalid chunk size" }),
            )
        })?;
        if chunk_len == 0 {
            // Drain trailing CRLF / trailer lines up to empty line.
            loop {
                let trailer = read_line_limited(reader, 1024)?;
                if trailer.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
            }
            return Ok(body);
        }
        if body.len().saturating_add(chunk_len) > MAX_BODY_BYTES {
            return Err(HttpResponse::json_value(
                413,
                "Payload Too Large",
                json!({
                    "error": "payload_too_large",
                    "message": format!("request body exceeds {MAX_BODY_BYTES} bytes"),
                }),
            ));
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        reader.read_exact(&mut body[start..]).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "incomplete_chunk", "message": "unexpected EOF reading chunk" }),
            )
        })?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "bad_chunk", "message": "missing CRLF after chunk" }),
            )
        })?;
        if crlf != *b"\r\n" {
            return Err(HttpResponse::json_value(
                400,
                "Bad Request",
                json!({ "error": "bad_chunk", "message": "expected CRLF after chunk" }),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        path::PathBuf,
        sync::{Arc, Mutex},
        time::Instant,
    };

    use image::{Rgb, RgbImage};
    use serde_json::{Map, Value, json};

    use super::{
        DEFAULT_PORT, LiveTools, MAX_BODY_BYTES, McpRouter, PortConfig, ToolOutput, ToolProvider,
        host_allowed, origin_allowed, start,
    };
    use crate::{
        guide::{Mark, Shape, Words},
        live::{
            CaptureBackend, FrameObservation, FrameSource, LiveState, RecognitionDiagnostics,
            WindowCaptureError, WindowSource,
        },
        opponent::Front,
        store::Counsel,
        watch::{Choice, Opponent, Screen, Status},
    };

    struct FakeFrames(Mutex<Option<RgbImage>>);

    impl FrameSource for FakeFrames {
        fn capture_game(&self) -> Result<Option<RgbImage>, String> {
            Ok(self.0.lock().unwrap().clone())
        }

        fn has_frame(&self) -> bool {
            self.0.lock().unwrap().is_some()
        }
    }

    struct FakeWindow(Mutex<Result<RgbImage, WindowCaptureError>>);

    impl WindowSource for FakeWindow {
        fn capture_window(&self, _hwnd: Option<isize>) -> Result<RgbImage, WindowCaptureError> {
            self.0.lock().unwrap().clone()
        }
    }

    fn send_raw_http(addr: SocketAddr, request: &str) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).expect("connect to test http mcp");
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response delimiter");
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let status = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        (status, head, raw[split + 4..].to_vec())
    }

    fn post_mcp(
        addr: SocketAddr,
        content_type: &str,
        origin: Option<&str>,
        host: Option<&str>,
        body: &str,
    ) -> (u16, Value) {
        let host_val = host.map_or_else(|| addr.to_string(), str::to_owned);
        let mut req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {host_val}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(origin) = origin {
            req.push_str(&format!("Origin: {origin}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        let (status, _, bytes) = send_raw_http(addr, &req);
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    fn rpc_call(addr: SocketAddr, method: &str, params: Value) -> Value {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let (status, body) = post_mcp(
            addr,
            "application/json; charset=utf-8",
            None,
            None,
            &msg.to_string(),
        );
        assert_eq!(status, 200, "unexpected HTTP status: {body}");
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 1);
        body
    }

    fn test_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bluearchive-rio-http-mcp-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn port_config_parses_default_ephemeral_custom_off_and_invalid() {
        assert_eq!(
            PortConfig::parse(None).unwrap(),
            PortConfig::Port(DEFAULT_PORT)
        );
        assert_eq!(
            PortConfig::parse(Some("")).unwrap(),
            PortConfig::Port(DEFAULT_PORT)
        );
        assert_eq!(PortConfig::parse(Some("0")).unwrap(), PortConfig::Port(0));
        assert_eq!(
            PortConfig::parse(Some("4800")).unwrap(),
            PortConfig::Port(4800)
        );
        for disabled in ["off", "OFF", "false", "disabled", "none"] {
            assert_eq!(
                PortConfig::parse(Some(disabled)).unwrap(),
                PortConfig::Disabled,
                "{disabled}"
            );
        }
        assert!(PortConfig::parse(Some("not-a-port")).is_err());
        assert!(PortConfig::parse(Some("70000")).is_err());
    }

    #[test]
    fn origin_and_host_allow_only_loopback() {
        for ok in [
            "http://127.0.0.1",
            "http://127.0.0.1:4732",
            "http://localhost",
            "http://localhost:5173",
        ] {
            assert!(origin_allowed(ok), "origin should be allowed: {ok}");
        }
        for bad in [
            "https://example.com",
            "http://example.com",
            "http://192.168.1.5:4732",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com:4732",
            "http://localhost:4732/path",
            "http://localhost:",
            "https://localhost:4732",
            "null",
        ] {
            assert!(!origin_allowed(bad), "origin should be rejected: {bad}");
        }
        assert!(host_allowed("127.0.0.1:4732"));
        assert!(host_allowed("localhost:4732"));
        assert!(host_allowed("localhost"));
        assert!(!host_allowed("evil.com:4732"));
        assert!(!host_allowed("127.0.0.1.evil.com:4732"));
    }

    #[test]
    fn http_mcp_protocol_and_security_guards_work_end_to_end() {
        let live = LiveState::new();
        let router = Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live))));
        let server = start(PortConfig::Port(0), router).unwrap().unwrap();
        let addr = server.addr();
        assert_eq!(addr.ip().to_string(), "127.0.0.1");

        // initialize negotiates protocol version and returns server capabilities.
        let init = rpc_call(
            addr,
            "initialize",
            json!({ "protocolVersion": "2025-03-26" }),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "bluearchive-rio");
        assert!(init["result"]["capabilities"]["tools"].is_object());

        // Unknown version falls back to newest supported.
        let init_new = rpc_call(
            addr,
            "initialize",
            json!({ "protocolVersion": "1999-01-01" }),
        );
        assert_eq!(init_new["result"]["protocolVersion"], "2025-06-18");

        // notifications/initialized returns 202 Accepted with empty body.
        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let (status, body) = post_mcp(addr, "application/json", None, None, &notif.to_string());
        assert_eq!(status, 202);
        assert_eq!(body, Value::Null);

        // tools/list advertises get_game_state and capture_screenshot.
        let list = rpc_call(addr, "tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["get_game_state", "capture_screenshot"]);

        // Security: reject non-JSON Content-Type with 415.
        let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
        let (status, _) = post_mcp(addr, "text/plain", None, None, &ping);
        assert_eq!(status, 415);

        // Security: reject foreign Origin with 403.
        let (status, body) = post_mcp(
            addr,
            "application/json",
            Some("https://evil.example"),
            None,
            &ping,
        );
        assert_eq!(status, 403);
        assert_eq!(body["error"], "foreign_origin");

        // Security: allow loopback Origin.
        let (status, body) = post_mcp(
            addr,
            "application/json",
            Some("http://localhost:5173"),
            None,
            &ping,
        );
        assert_eq!(status, 200);
        assert_eq!(body["result"], json!({}));

        // Security: reject foreign Host (DNS rebinding guard) with 403.
        let (status, body) = post_mcp(
            addr,
            "application/json",
            None,
            Some("evil.example:4732"),
            &ping,
        );
        assert_eq!(status, 403);
        assert_eq!(body["error"], "foreign_host");

        // Security: reject oversized Content-Length with 413 before buffering.
        let huge_req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let (status, _, _) = send_raw_http(addr, &huge_req);
        assert_eq!(status, 413);

        // Method and path guards.
        let get_req = format!("GET /mcp HTTP/1.1\r\nHost: {addr}\r\n\r\n");
        let (status, head, _) = send_raw_http(addr, &get_req);
        assert_eq!(status, 405);
        assert!(head.contains("Allow: POST"));

        let wrong_path = format!(
            "POST /other HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        let (status, _, _) = send_raw_http(addr, &wrong_path);
        assert_eq!(status, 404);

        // Malformed JSON yields 400 + JSON-RPC -32700.
        let (status, body) = post_mcp(addr, "application/json", None, None, "{bad json");
        assert_eq!(status, 400);
        assert_eq!(body["error"]["code"], -32700);

        // Chunked Transfer-Encoding works for compliant clients.
        let chunked_body = ping;
        let chunked_req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunked_body}\r\n0\r\n\r\n",
            chunked_body.len()
        );
        let (status, _, bytes) = send_raw_http(addr, &chunked_req);
        assert_eq!(status, 200);
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed["result"], json!({}));
    }

    #[test]
    fn live_tools_report_state_and_capture_game_overlay_window_inline_and_file() {
        let frames = Arc::new(FakeFrames(Mutex::new(None)));
        let window_img = RgbImage::from_pixel(320, 240, Rgb([40, 80, 120]));
        let windows = Arc::new(FakeWindow(Mutex::new(Ok(window_img))));
        let live = LiveState::new()
            .with_frame_source(frames.clone())
            .with_window_source(windows.clone());
        let dir = test_temp_dir("capture");
        let tools = LiveTools::new(live.clone()).with_screenshot_dir(dir.clone());
        let router = Arc::new(McpRouter::new().with_provider(Arc::new(tools)));
        let server = start(PortConfig::Port(0), router).unwrap().unwrap();
        let addr = server.addr();

        // 1. Game not running: get_game_state succeeds, game screenshot returns clear error.
        let res = rpc_call(
            addr,
            "tools/call",
            json!({ "name": "get_game_state", "arguments": {} }),
        );
        assert_eq!(res["result"]["isError"], false);
        let state: Value =
            serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(state["status"], "no_game");
        assert_eq!(state["game_window"]["found"], false);
        assert_eq!(state["game_window"]["frame_available"], false);

        let missing = rpc_call(
            addr,
            "tools/call",
            json!({ "name": "capture_screenshot", "arguments": { "target": "game" } }),
        );
        assert_eq!(missing["result"]["isError"], true);
        let missing_err: Value =
            serde_json::from_str(missing["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(missing_err["error"], "no_game_frame");
        assert_eq!(missing_err["status"], "no_game");

        // 2. Active game frame + opponent + choice + overlay marks.
        let base_frame = RgbImage::from_pixel(1920, 1080, Rgb([15, 25, 35]));
        *frames.0.lock().unwrap() = Some(base_frame);
        let front = Front {
            first: 10005,
            specials: [20016, 20008],
        };
        live.set_opponent(Some(&Opponent {
            front,
            name: None,
            counsel: Counsel { likely: Vec::new() },
            held: None,
        }));
        live.set_choice(Some(&Choice {
            front,
            name: None,
            rest: [10037, 10062, 10006],
            attack: Some([10005, 10037, 10059, 10006, 20016, 20008]),
        }));
        let marks = vec![
            Mark::Pick((1046.0, 372.0, 1242.0, 640.0), Shape::Rounded),
            Mark::Say {
                words: Words::Kept,
                at: (1322.0, 226.0),
                tall: 56.0,
            },
        ];
        live.set_gpu_backend_info(Some("Test D3D11 Adapter".to_owned()), None);
        live.record_frame(FrameObservation {
            origin: Some((120, 40)),
            size: (1920, 1080),
            in_front: true,
            backend: CaptureBackend::Gpu,
            frame_changed: true,
            inspected: true,
            now: Instant::now(),
            screen: Some(Screen::Formation),
            marks: &marks,
            overlay_visible: true,
            diagnostics: Some(RecognitionDiagnostics {
                last_read_kind: "formation",
                formation_visible_cards: Some(12),
                ..Default::default()
            }),
        });

        let res = rpc_call(
            addr,
            "tools/call",
            json!({ "name": "get_game_state", "arguments": {} }),
        );
        let state: Value =
            serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(state["status"], "watching");
        assert_eq!(state["game_window"]["origin"], json!({ "x": 120, "y": 40 }));
        assert_eq!(
            state["game_window"]["size"],
            json!({ "width": 1920, "height": 1080 })
        );
        assert_eq!(state["game_window"]["in_front"], true);
        assert_eq!(state["game_window"]["backend"], "gpu");
        assert_eq!(state["game_window"]["gpu_adapter"], "Test D3D11 Adapter");
        assert!(state["game_window"]["gpu_fallback_reason"].is_null());
        assert_eq!(state["game_window"]["inspect_count"], 1);
        assert_eq!(state["game_window"]["frame_stats"]["frames_per_sec"], 1);
        assert_eq!(
            state["game_window"]["frame_stats"]["diff_changed_per_sec"],
            1
        );
        assert_eq!(state["game_window"]["frame_stats"]["inspect_per_sec"], 1);
        assert_eq!(state["screen"]["kind"], "formation");
        assert_eq!(state["opponent"]["front"]["d1"]["id"], 10005);
        assert_eq!(state["choice"]["rest"][0]["id"], 10037);
        assert_eq!(state["overlay"]["mark_count"], 2);
        assert_eq!(state["diagnostics"]["formation_visible_cards"], 12);

        // 3. Inline PNG screenshot of "game" with max_width resize.
        let game_shot = rpc_call(
            addr,
            "tools/call",
            json!({
                "name": "capture_screenshot",
                "arguments": { "target": "game", "output": "inline", "format": "png", "max_width": 640 }
            }),
        );
        assert_eq!(game_shot["result"]["isError"], false);
        assert_eq!(game_shot["result"]["content"][0]["type"], "image");
        assert_eq!(game_shot["result"]["content"][0]["mimeType"], "image/png");
        let game_b64 = game_shot["result"]["content"][0]["data"].as_str().unwrap();
        assert!(!game_b64.is_empty());
        let meta: Value =
            serde_json::from_str(game_shot["result"]["content"][1]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(meta["width"], 640);
        assert_eq!(meta["height"], 360);
        assert_eq!(meta["original_width"], 1920);
        assert_eq!(meta["mark_count"], 0);

        // 3b. Inline PNG screenshot of "overlay" differs from raw "game" when marks are drawn.
        let overlay_inline = rpc_call(
            addr,
            "tools/call",
            json!({
                "name": "capture_screenshot",
                "arguments": { "target": "overlay", "output": "inline", "format": "png", "max_width": 640 }
            }),
        );
        assert_eq!(overlay_inline["result"]["isError"], false);
        let overlay_b64 = overlay_inline["result"]["content"][0]["data"]
            .as_str()
            .unwrap();
        assert_ne!(
            overlay_b64, game_b64,
            "overlay marks must visibly alter screenshot"
        );

        // 4. File JPEG screenshot of "overlay" saved under temp dir.
        let overlay_shot = rpc_call(
            addr,
            "tools/call",
            json!({
                "name": "capture_screenshot",
                "arguments": { "target": "overlay", "output": "file", "format": "jpeg" }
            }),
        );
        assert_eq!(overlay_shot["result"]["isError"], false);
        let overlay_meta: Value = serde_json::from_str(
            overlay_shot["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(overlay_meta["target"], "overlay");
        assert_eq!(overlay_meta["format"], "jpeg");
        assert_eq!(overlay_meta["mark_count"], 2);
        let saved_path = PathBuf::from(overlay_meta["path"].as_str().unwrap());
        assert!(saved_path.starts_with(&dir));
        let saved_bytes = std::fs::read(&saved_path).unwrap();
        assert!(saved_bytes.starts_with(&[0xff, 0xd8, 0xff]));

        // 5. "window" screenshot succeeds when Rio window is available, and fails cleanly when not.
        let win_shot = rpc_call(
            addr,
            "tools/call",
            json!({ "name": "capture_screenshot", "arguments": { "target": "window" } }),
        );
        assert_eq!(win_shot["result"]["isError"], false);
        assert_eq!(win_shot["result"]["content"][0]["type"], "image");

        *windows.0.lock().unwrap() = Err(WindowCaptureError::Unavailable(
            "Rio のウィンドウは非表示です".to_owned(),
        ));
        let win_err = rpc_call(
            addr,
            "tools/call",
            json!({ "name": "capture_screenshot", "arguments": { "target": "window" } }),
        );
        assert_eq!(win_err["result"]["isError"], true);
        let err_json: Value =
            serde_json::from_str(win_err["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(err_json["error"], "window_unavailable");

        // 6. Paused and Failed states preserve clear status reporting without panicking.
        live.set_paused(true);
        let paused_res = rpc_call(
            addr,
            "tools/call",
            json!({ "name": "get_game_state", "arguments": {} }),
        );
        let paused_state: Value =
            serde_json::from_str(paused_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(paused_state["status"], "paused");
        assert_eq!(paused_state["paused"], true);
        assert_eq!(paused_state["overlay"]["visible"], false);

        live.note_idle_or_paused(Status::Failed("capture denied".to_owned()), false);
        let failed_res = rpc_call(
            addr,
            "tools/call",
            json!({ "name": "get_game_state", "arguments": {} }),
        );
        let failed_state: Value =
            serde_json::from_str(failed_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(failed_state["status"], "failed");
        assert_eq!(failed_state["status_detail"], "capture denied");

        // 7. Invalid capture_screenshot parameters are cleanly rejected.
        for (args, code) in [
            (json!({ "target": "desktop" }), "invalid_target"),
            (json!({ "output": "url" }), "invalid_output"),
            (json!({ "format": "bmp" }), "invalid_format"),
            (json!({ "max_width": 10 }), "invalid_max_width"),
        ] {
            let err_res = rpc_call(
                addr,
                "tools/call",
                json!({ "name": "capture_screenshot", "arguments": args }),
            );
            assert_eq!(err_res["result"]["isError"], true);
            let err_body: Value =
                serde_json::from_str(err_res["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(err_body["error"], code);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_disabled_and_bind_conflict_are_handled_gracefully() {
        let router =
            Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(LiveState::new()))));
        assert!(
            start(PortConfig::Disabled, Arc::clone(&router))
                .unwrap()
                .is_none()
        );

        let first = start(PortConfig::Port(0), Arc::clone(&router))
            .unwrap()
            .unwrap();
        let conflict = start(PortConfig::Port(first.addr().port()), router);
        assert!(
            conflict.is_err(),
            "binding the same port twice returns Err instead of panicking"
        );
    }

    #[test]
    fn router_supports_plugging_additional_tool_providers() {
        struct ExtraUiTools;
        impl ToolProvider for ExtraUiTools {
            fn list_tools(&self) -> Vec<Value> {
                vec![json!({
                    "name": "ui_ping",
                    "description": "test extension tool",
                    "inputSchema": { "type": "object", "properties": {} },
                })]
            }

            fn call_tool(&self, name: &str, _arguments: &Map<String, Value>) -> Option<ToolOutput> {
                (name == "ui_ping").then(|| ToolOutput::json(json!({ "ok": true })))
            }
        }

        let router = McpRouter::new()
            .with_provider(Arc::new(LiveTools::new(LiveState::new())))
            .with_provider(Arc::new(ExtraUiTools));
        let list_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let list_resp = router.handle_json_rpc(list_req.to_string().as_bytes());
        let list_json: Value = serde_json::from_slice(&list_resp.body).unwrap();
        let names: Vec<&str> = list_json["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["get_game_state", "capture_screenshot", "ui_ping"]);

        let call_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "ui_ping", "arguments": {} },
        });
        let call_resp = router.handle_json_rpc(call_req.to_string().as_bytes());
        let call_json: Value = serde_json::from_slice(&call_resp.body).unwrap();
        assert_eq!(call_json["result"]["isError"], false);
        assert_eq!(call_json["result"]["content"][0]["text"], "{\"ok\":true}");
    }
}
