//! The server: what each message is answered with, in JSON-RPC 2.0, written by hand on
//! `serde_json` values.
//!
//! The server speaks both eras of the protocol on one process:
//!
//! - **Legacy** (revisions 2024-11-05, 2025-03-26, 2025-06-18 and
//!   2025-11-25): the client sends `initialize`, the server answers with the
//!   client's revision when it knows it, else its newest legacy one, and
//!   then serves `tools/list`, `tools/call` and `ping`.
//! - **Modern** (revision 2026-07-28): no handshake; every request carries
//!   `io.modelcontextprotocol/protocolVersion` and `clientCapabilities` in
//!   `params._meta`, and is answered on its own (`server/discover` too).
//!   An unknown revision gets `UnsupportedProtocolVersion` (-32022) listing
//!   the supported ones.
//!
//! A request cancelled (`notifications/cancelled`) before it runs is never
//! run; one cancelled while it runs gets no answer (a file it wrote stays).

use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::limits::MAX_BATCH;
use crate::schema;
use crate::stdio::log;
use crate::tool::{Args, Refusal, Tool, ToolOut};

/// The modern revision this server speaks.
pub const MODERN: &str = "2026-07-28";
/// The legacy revisions it answers `initialize` with, newest first.
pub const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Caching hints on cacheable results in revision 2026-07-28 (its "Caching"
/// utility): `server/discover`, the lists, and resource reads. Every one is
/// fixed for the life of the process (`listChanged` is false), so an hour.
/// Public: none holds user data, and each is the same for every caller of
/// this server (the specification's advice for tool lists). `prompts/get` is
/// left out: its answer holds what the caller passed in.
pub const CACHE_TTL_MS: u64 = 3_600_000;
/// See [`CACHE_TTL_MS`].
pub const CACHE_SCOPE: &str = "public";
/// The methods whose results carry [`CACHE_TTL_MS`] and [`CACHE_SCOPE`].
const CACHEABLE: &[&str] = &[
    "server/discover",
    "tools/list",
    "prompts/list",
    "resources/list",
    "resources/templates/list",
    "resources/read",
];

pub(crate) const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const UNSUPPORTED_VERSION: i64 = -32022;
/// The specification's "Resource not found".
const RESOURCE_NOT_FOUND: i64 = -32002;

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

/// A JSON-RPC error.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub(crate) fn new(code: i64, message: impl Into<String>) -> RpcError {
        RpcError {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// Which era a request is served in.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy(String),
}

impl Era {
    /// Whether results may carry `structuredContent` (2025-06-18 on).
    fn structured(&self) -> bool {
        match self {
            Era::Modern => true,
            Era::Legacy(v) => v.as_str() >= "2025-06-18",
        }
    }
}

/// Who the server says it is. The version is the app's own
/// (`env!("CARGO_PKG_VERSION")` in the app).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The program's name, also in front of every log line (`method-budget`).
    pub name: &'static str,
    /// The name for people (`Method Budget`).
    pub title: &'static str,
    pub version: &'static str,
    /// What an agent should know before it calls a tool.
    pub instructions: &'static str,
}

impl Identity {
    fn info(&self) -> Value {
        json!({"name": self.name, "title": self.title, "version": self.version})
    }
}

/// What an app offers besides tools: resources and prompts. Plain functions, because the
/// lists and the resources are marked as cacheable by anyone: they must be fixed text, the
/// same for every caller, with nothing from a user's files.
#[derive(Clone, Copy)]
pub struct Catalog {
    /// `resources/list`'s entries.
    pub resources: fn() -> Vec<Value>,
    /// The contents of the resource at a URI, if there is one.
    pub read: fn(&str) -> Option<Value>,
    /// `prompts/list`'s entries.
    pub prompts: fn() -> Vec<Value>,
    /// `prompts/get`'s result for a name and its arguments, or why it can't be given.
    pub prompt: fn(&str, &Map<String, Value>) -> Result<Value, String>,
}

/// Everything a server is made of.
pub struct Setup<C, E = Refusal> {
    pub identity: Identity,
    /// Every tool, in the order `tools/list` gives them.
    pub tools: Vec<Tool<C, E>>,
    /// Hide, and refuse, every tool that writes.
    pub read_only: bool,
    /// What the tools work with.
    pub ctx: C,
    /// Resources and prompts; with `None` the server offers only tools.
    pub catalog: Option<Catalog>,
}

/// An app's settings for a server, which say what to make it of.
pub trait App {
    /// What the tools work with.
    type Ctx;
    /// The tools' error.
    type Error: Into<Refusal>;
    /// The server's parts, or why it can't start.
    fn setup(&self) -> Result<Setup<Self::Ctx, Self::Error>, String>;
}

/// The server: its tools, what they work with, and the legacy session, if any.
pub struct Server<C, E = Refusal> {
    identity: Identity,
    tools: Vec<Tool<C, E>>,
    hidden: Vec<&'static str>,
    ctx: C,
    read_only: bool,
    catalog: Option<Catalog>,
    legacy: Option<String>,
}

impl Catalog {
    /// The answer to a resource or prompt method, or that there is no such method.
    fn serve(&self, method: &str, params: &Map<String, Value>) -> Result<Value, RpcError> {
        match method {
            "prompts/list" => {
                no_cursor(params)?;
                Ok(json!({"prompts": (self.prompts)()}))
            }
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).ok_or_else(|| {
                    RpcError::new(
                        INVALID_PARAMS,
                        "Invalid params: prompts/get needs a prompt name",
                    )
                })?;
                let empty = Map::new();
                let args = match params.get("arguments") {
                    None | Some(Value::Null) => &empty,
                    Some(Value::Object(a)) => a,
                    Some(_) => {
                        return Err(RpcError::new(
                            INVALID_PARAMS,
                            "Invalid params: arguments must be an object",
                        ));
                    }
                };
                (self.prompt)(name, args)
                    .map_err(|m| RpcError::new(INVALID_PARAMS, format!("Invalid params: {m}")))
            }
            "resources/list" => {
                no_cursor(params)?;
                Ok(json!({"resources": (self.resources)()}))
            }
            "resources/templates/list" => {
                no_cursor(params)?;
                Ok(json!({"resourceTemplates": []}))
            }
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).ok_or_else(|| {
                    RpcError::new(INVALID_PARAMS, "Invalid params: resources/read needs a uri")
                })?;
                match (self.read)(uri) {
                    Some(contents) => Ok(json!({"contents": [contents]})),
                    None => Err(RpcError {
                        code: RESOURCE_NOT_FOUND,
                        message: "Resource not found".into(),
                        data: Some(json!({"uri": uri})),
                    }),
                }
            }
            _ => Err(not_found(method)),
        }
    }
}

impl<C, E: Into<Refusal>> Server<C, E> {
    pub fn new<A: App<Ctx = C, Error = E>>(app: &A) -> Result<Server<C, E>, String> {
        let setup = app.setup()?;
        let read_only = setup.read_only;
        let (tools, hidden): (Vec<_>, Vec<_>) = setup
            .tools
            .into_iter()
            .partition(|t| !(read_only && t.mutating));
        Ok(Server {
            identity: setup.identity,
            tools,
            hidden: hidden.iter().map(|t| t.name).collect(),
            ctx: setup.ctx,
            read_only,
            catalog: setup.catalog,
            legacy: None,
        })
    }

    /// The tools on offer (the hidden ones not counted).
    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    /// What the tools work with.
    pub fn ctx(&self) -> &C {
        &self.ctx
    }

    /// What the server offers, as `initialize` and `server/discover` say it.
    fn capabilities(&self) -> Value {
        match self.catalog {
            None => json!({"tools": {"listChanged": false}}),
            Some(_) => json!({
                "tools": {"listChanged": false},
                "resources": {"listChanged": false, "subscribe": false},
                "prompts": {"listChanged": false},
            }),
        }
    }

    /// Handles one message (or a batch); the response to send, if any.
    pub fn handle(&mut self, msg: Value) -> Option<Value> {
        match msg {
            Value::Array(items) if items.is_empty() => Some(error_response(
                Value::Null,
                &RpcError::new(INVALID_REQUEST, "Invalid Request: an empty batch"),
            )),
            Value::Array(items) if items.len() > MAX_BATCH => Some(error_response(
                Value::Null,
                &RpcError::new(
                    INVALID_REQUEST,
                    format!("Invalid Request: a batch holds at most {MAX_BATCH} messages"),
                ),
            )),
            Value::Array(items) => {
                let out: Vec<Value> = items
                    .into_iter()
                    .filter_map(|m| self.handle_one(m))
                    .collect();
                (!out.is_empty()).then_some(Value::Array(out))
            }
            other => self.handle_one(other),
        }
    }

    fn handle_one(&mut self, msg: Value) -> Option<Value> {
        let Value::Object(m) = msg else {
            return Some(error_response(
                Value::Null,
                &RpcError::new(
                    INVALID_REQUEST,
                    "Invalid Request: a message is a JSON object",
                ),
            ));
        };
        let method = m.get("method");
        // A response to us: we never send requests, so there is nothing to do.
        if method.is_none() && (m.contains_key("result") || m.contains_key("error")) {
            return None;
        }
        let id = match m.get("id") {
            None => None,
            Some(v @ Value::String(_)) => Some(v.clone()),
            Some(v @ Value::Number(n)) if n.is_i64() || n.is_u64() => Some(v.clone()),
            Some(_) => {
                return Some(error_response(
                    Value::Null,
                    &RpcError::new(
                        INVALID_REQUEST,
                        "Invalid Request: id must be a string or an integer",
                    ),
                ));
            }
        };
        let reply_id = id.clone().unwrap_or(Value::Null);
        if m.get("jsonrpc") != Some(&json!("2.0")) {
            return Some(error_response(
                reply_id,
                &RpcError::new(INVALID_REQUEST, "Invalid Request: jsonrpc must be \"2.0\""),
            ));
        }
        let Some(Value::String(method)) = method else {
            return Some(error_response(
                reply_id,
                &RpcError::new(INVALID_REQUEST, "Invalid Request: method must be a string"),
            ));
        };
        let params = match m.get("params") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(p)) => p.clone(),
            Some(_) => {
                return id.map(|id| {
                    error_response(
                        id,
                        &RpcError::new(INVALID_PARAMS, "Invalid params: params must be an object"),
                    )
                });
            }
        };
        let Some(id) = id else {
            self.notification(method);
            return None;
        };
        Some(match self.request(method, &params) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => error_response(id, &e),
        })
    }

    fn notification(&mut self, method: &str) {
        // `notifications/initialized` needs nothing; `notifications/cancelled`
        // is handled by the read loop before requests run; anything else is
        // ignored, as notifications are.
        if method != "notifications/initialized" && method != "notifications/cancelled" {
            // The client's own text: shown quoted, with control characters escaped, cut short.
            let shown: String = method.chars().take(60).collect();
            log(&format!(
                "{} mcp: ignored notification {shown:?}",
                self.identity.name
            ));
        }
    }

    fn request(&mut self, method: &str, params: &Map<String, Value>) -> Result<Value, RpcError> {
        if method == "initialize" {
            return self.initialize(params);
        }
        let meta = params.get("_meta").and_then(Value::as_object);
        if let Some(v) = meta.and_then(|m| m.get(META_VERSION)) {
            let requested = v.as_str().unwrap_or_default();
            if requested != MODERN {
                let mut supported = vec![MODERN];
                supported.extend_from_slice(LEGACY);
                return Err(RpcError {
                    code: UNSUPPORTED_VERSION,
                    message: "Unsupported protocol version".into(),
                    data: Some(json!({"supported": supported, "requested": v})),
                });
            }
            if !meta
                .and_then(|m| m.get(META_CAPABILITIES))
                .is_some_and(Value::is_object)
            {
                return Err(RpcError::new(
                    INVALID_PARAMS,
                    format!("Invalid params: _meta needs {META_CAPABILITIES}"),
                ));
            }
            let mut result = self.dispatch(method, params, &Era::Modern)?;
            if let Value::Object(r) = &mut result {
                r.insert("resultType".into(), json!("complete"));
                if CACHEABLE.contains(&method) {
                    r.insert("ttlMs".into(), json!(CACHE_TTL_MS));
                    r.insert("cacheScope".into(), json!(CACHE_SCOPE));
                }
                let meta = r
                    .entry("_meta")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(meta) = meta {
                    meta.insert(META_SERVER.into(), self.identity.info());
                }
            }
            return Ok(result);
        }
        if method == "ping" {
            return Ok(json!({}));
        }
        match self.legacy.clone() {
            Some(v) => self.dispatch(method, params, &Era::Legacy(v)),
            None => Err(RpcError::new(
                INVALID_PARAMS,
                format!(
                    "Invalid params: send initialize first, or give every request \
                     _meta.{META_VERSION} ({MODERN}) and _meta.{META_CAPABILITIES}"
                ),
            )),
        }
    }

    fn initialize(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RpcError::new(
                    INVALID_PARAMS,
                    "Invalid params: initialize needs protocolVersion",
                )
            })?;
        let chosen = LEGACY
            .iter()
            .find(|v| **v == requested)
            .copied()
            .unwrap_or(LEGACY[0]);
        self.legacy = Some(chosen.to_string());
        Ok(json!({
            "protocolVersion": chosen,
            "capabilities": self.capabilities(),
            "serverInfo": self.identity.info(),
            "instructions": self.identity.instructions,
        }))
    }

    fn dispatch(
        &mut self,
        method: &str,
        params: &Map<String, Value>,
        era: &Era,
    ) -> Result<Value, RpcError> {
        match method {
            "server/discover" if *era == Era::Modern => {
                let mut supported = vec![MODERN];
                supported.extend_from_slice(LEGACY);
                Ok(json!({
                    "supportedVersions": supported,
                    "capabilities": self.capabilities(),
                    "instructions": self.identity.instructions,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                no_cursor(params)?;
                let list: Vec<Value> = self.tools.iter().map(Tool::describe).collect();
                Ok(json!({"tools": list}))
            }
            "tools/call" => self.call(params, era),
            _ => match self.catalog {
                Some(catalog) => catalog.serve(method, params),
                None => Err(not_found(method)),
            },
        }
    }

    fn call(&mut self, params: &Map<String, Value>, era: &Era) -> Result<Value, RpcError> {
        let name = params.get("name").and_then(Value::as_str).ok_or_else(|| {
            RpcError::new(
                INVALID_PARAMS,
                "Invalid params: tools/call needs a tool name",
            )
        })?;
        let empty = Map::new();
        let args = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(a)) => a,
            Some(_) => {
                return Err(RpcError::new(
                    INVALID_PARAMS,
                    "Invalid params: arguments must be an object",
                ));
            }
        };
        let Some(i) = self.tools.iter().position(|t| t.name == name) else {
            let why = if self.read_only && self.hidden.contains(&name) {
                " (this server was started with --read-only)"
            } else {
                ""
            };
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!("Unknown tool: {name}{why}"),
            ));
        };
        let started = Instant::now();
        let tool = &self.tools[i];
        let outcome = match schema::validate(&(tool.schema)(), &Value::Object(args.clone()), "") {
            Err(e) => Err(Refusal::invalid(format!("{name}: {e}"))),
            Ok(()) => {
                let run = tool.run;
                let ctx = &mut self.ctx;
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(ctx, &Args(args)).map_err(Into::into)
                })) {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        let ms = started.elapsed().as_millis();
                        log(&call_log_line(
                            self.identity.name,
                            name,
                            Called::Panicked,
                            ms,
                        ));
                        return Err(RpcError::new(
                            INTERNAL_ERROR,
                            format!("Internal error in {name}"),
                        ));
                    }
                }
            }
        };
        let how = match &outcome {
            Ok(_) => Called::Ok,
            Err(e) => Called::Refused(e.kind),
        };
        let ms = started.elapsed().as_millis();
        log(&call_log_line(self.identity.name, name, how, ms));
        Ok(tool_result(outcome, era.structured()))
    }
}

/// How a tools/call ended, for its stderr line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Called<'a> {
    Ok,
    /// A tool error, by its kind.
    Refused(&'a str),
    /// The tool panicked (the caller gets an internal error).
    Panicked,
}

/// The one stderr line every tools/call writes, however it ended, a tool
/// that panics included: the server's name, the tool's, how it ended and the
/// time taken. Nothing from a file.
pub fn call_log_line(server: &str, tool: &str, how: Called, ms: u128) -> String {
    let what = match how {
        Called::Ok => "ok".to_string(),
        Called::Refused(kind) => format!("refused: {kind}"),
        Called::Panicked => "panicked".to_string(),
    };
    format!("{server} mcp: {tool} {what} ({ms} ms)")
}

fn not_found(method: &str) -> RpcError {
    RpcError::new(METHOD_NOT_FOUND, format!("Method not found: {method}"))
}

/// Refuses a `cursor`: every list here fits on one page.
fn no_cursor(params: &Map<String, Value>) -> Result<(), RpcError> {
    if params.get("cursor").is_some_and(|c| !c.is_null()) {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "Invalid params: unknown cursor",
        ));
    }
    Ok(())
}

/// A `tools/call` result: the summary and the JSON as text, the JSON as
/// `structuredContent` (from 2025-06-18), or the error with `isError`.
fn tool_result(outcome: Result<ToolOut, Refusal>, structured: bool) -> Value {
    let (content, data, is_error) = match outcome {
        Ok(out) => {
            let text = serde_json::to_string(&out.data).unwrap_or_default();
            (
                vec![
                    json!({"type": "text", "text": out.summary}),
                    json!({"type": "text", "text": text}),
                ],
                out.data,
                false,
            )
        }
        Err(e) => (
            vec![json!({"type": "text", "text": e.message})],
            json!({"error": {"kind": e.kind, "message": e.message}}),
            true,
        ),
    };
    let mut r = json!({"content": content, "isError": is_error});
    if structured {
        r["structuredContent"] = data;
    }
    r
}

pub(crate) fn error_response(id: Value, e: &RpcError) -> Value {
    let mut err = json!({"code": e.code, "message": e.message});
    if let Some(d) = &e.data {
        err["data"] = d.clone();
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err})
}
