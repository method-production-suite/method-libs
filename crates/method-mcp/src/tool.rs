//! A tool, what it is given, and what it gives back.

use serde_json::{Map, Value, json};

/// What a tool returns when it works.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOut {
    /// One or two sentences for a person.
    pub summary: String,
    /// The result for a program.
    pub data: Value,
}

/// Why a tool didn't do what it was asked. Returned to the client as a tool result with
/// `isError: true`, so a model can read it and try again.
///
/// An app may use this as its tools' error, or keep its own type with a `From` each way. Its
/// own is needed to make errors from its engine's with `?`: Rust lets an app implement
/// `From<EngineError>` only for a type of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// What clients see as the error's kind: `invalid_input`, `not_found`, `refused`,
    /// `conflict`, `path_refused` or `io` from the constructors here. Passed on as it is.
    pub kind: &'static str,
    pub message: String,
}

impl Refusal {
    fn new(kind: &'static str, m: impl Into<String>) -> Refusal {
        Refusal {
            kind,
            message: m.into(),
        }
    }
    pub fn invalid(m: impl Into<String>) -> Refusal {
        Refusal::new("invalid_input", m)
    }
    pub fn not_found(m: impl Into<String>) -> Refusal {
        Refusal::new("not_found", m)
    }
    pub fn refused(m: impl Into<String>) -> Refusal {
        Refusal::new("refused", m)
    }
    pub fn conflict(m: impl Into<String>) -> Refusal {
        Refusal::new("conflict", m)
    }
    pub fn path(m: impl Into<String>) -> Refusal {
        Refusal::new("path_refused", m)
    }
    pub fn io(m: impl Into<String>) -> Refusal {
        Refusal::new("io", m)
    }
}

impl From<String> for Refusal {
    fn from(m: String) -> Refusal {
        Refusal::invalid(m)
    }
}

/// A tool: `C` is what the app's tools work with, `E` their error.
pub struct Tool<C, E = Refusal> {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// Writes a file. Hidden (and refused) when the server is read-only.
    pub mutating: bool,
    /// Removes or replaces something (a hint for clients).
    pub destructive: bool,
    /// Its input schema, made with [`crate::schema`]. Every call's arguments are checked
    /// against it before the tool runs.
    pub schema: fn() -> Value,
    /// Does the work. If it panics the client gets an internal error and the server goes on
    /// with the same `C`, as the panic left it. So a tool must not leave `C` half changed:
    /// work on a copy, and put it in place once nothing more can fail.
    pub run: fn(&mut C, &Args) -> Result<ToolOut, E>,
}

impl<C, E> Tool<C, E> {
    /// The tool as `tools/list` describes it.
    pub fn describe(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": (self.schema)(),
            "annotations": {
                "title": self.title,
                "readOnlyHint": !self.mutating,
                "destructiveHint": self.mutating && self.destructive,
                "idempotentHint": !self.mutating,
                "openWorldHint": false,
            },
        })
    }
}

/// A tool call's arguments, already checked against the tool's schema.
pub struct Args<'a>(pub &'a Map<String, Value>);

impl Args<'_> {
    /// The value, unless it is missing or `null`.
    pub fn get(&self, k: &str) -> Option<&Value> {
        self.0.get(k).filter(|v| !v.is_null())
    }
    /// Whether the key is there, `null` included (null clears a value).
    pub fn has(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
    pub fn str(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(Value::as_str)
    }
    pub fn req(&self, k: &str) -> Result<&str, Refusal> {
        self.str(k).ok_or_else(|| required(k))
    }
    /// The flag, `false` when it isn't given.
    pub fn bool(&self, k: &str) -> bool {
        self.opt_bool(k).unwrap_or(false)
    }
    pub fn opt_bool(&self, k: &str) -> Option<bool> {
        self.get(k).and_then(Value::as_bool)
    }
    pub fn u64(&self, k: &str) -> Option<u64> {
        self.get(k).and_then(Value::as_u64)
    }
    /// A whole number the schema keeps within `u32`.
    pub fn u32(&self, k: &str) -> Option<u32> {
        self.get(k).and_then(to_u32)
    }
    pub fn req_u32(&self, k: &str) -> Result<u32, Refusal> {
        self.u32(k).ok_or_else(|| required(k))
    }
    /// The list, empty when it isn't given.
    pub fn list(&self, k: &str) -> &[Value] {
        self.get(k)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
    pub fn strings(&self, k: &str) -> Vec<String> {
        self.list(k)
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    }
    pub fn u32s(&self, k: &str) -> Vec<u32> {
        self.list(k).iter().filter_map(to_u32).collect()
    }
}

fn to_u32(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn required(k: &str) -> Refusal {
    Refusal::invalid(format!("`{k}` is required"))
}
