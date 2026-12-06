//! A Model Context Protocol server over stdio, for an app that offers its own tools to coding
//! agents: the JSON-RPC messages, the version negotiation, the tool calls and the input
//! schemas. Method Budget, Method Schedule and Method Reader each had a copy of this code.
//!
//! An app implements [`App`] for its own settings, which gives a [`Setup`]: its name, its
//! [`Tool`]s, and the value they all work with. [`Server::new`] makes the server from it, and
//! [`run`] answers messages until the input ends.
//!
//! **This crate has no file, network or process access, and must never get any.** Which files
//! a client may reach is the app's decision, made in the app's own tools, where that app's
//! rules and tests are.
//!
//! The protocol goes out on the writer given to [`run`] and nowhere else. Logs go to stderr:
//! a line per tool call with the tool's name, how it ended and how long it took, never
//! anything a tool read. (When a tool panics, the program's own panic hook also prints the
//! panic's message to stderr, as it does for any panic.)
//!
//! A tool that panics is answered with an internal error, and the server goes on. That needs
//! the program built with unwinding panics, Rust's default.
//!
//! ```
//! use method_mcp::{App, Args, Identity, Refusal, Server, Setup, Tool, ToolOut, schema};
//! use serde_json::json;
//!
//! struct Config;
//!
//! fn greet(_: &mut (), a: &Args) -> Result<ToolOut, Refusal> {
//!     let name = a.req("name")?;
//!     Ok(ToolOut { summary: format!("Hello, {name}."), data: json!({"name": name}) })
//! }
//!
//! impl App for Config {
//!     type Ctx = ();
//!     type Error = Refusal;
//!     fn setup(&self) -> Result<Setup<(), Refusal>, String> {
//!         Ok(Setup {
//!             identity: Identity {
//!                 name: "method-example",
//!                 title: "Method Example",
//!                 version: env!("CARGO_PKG_VERSION"),
//!                 instructions: "Greets people.",
//!             },
//!             tools: vec![Tool {
//!                 name: "greet",
//!                 title: "Greet",
//!                 description: "Say hello to someone by name.",
//!                 mutating: false,
//!                 destructive: false,
//!                 schema: || schema::object(vec![("name", schema::name("Who."))], &["name"]),
//!                 run: greet,
//!             }],
//!             read_only: false,
//!             ctx: (),
//!             catalog: None,
//!         })
//!     }
//! }
//!
//! let mut server = Server::new(&Config).unwrap();
//! let answer = server.handle(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
//! assert_eq!(answer, Some(json!({"jsonrpc": "2.0", "id": 1, "result": {}})));
//! ```

pub mod schema;
mod server;
mod stdio;
mod tool;

pub use server::{
    App, CACHE_SCOPE, CACHE_TTL_MS, Called, Catalog, Identity, LEGACY, MODERN, RpcError, Server,
    Setup, call_log_line,
};
pub use stdio::{Incoming, Scripted, Source, parse_line, read_line, run, spawn_reader};
pub use tool::{Args, Refusal, Tool, ToolOut};

/// Limits on what a server accepts, so a confused or hostile client can't make it use
/// unbounded memory or time. An app's own limits stay in the app.
pub mod limits {
    /// Longest protocol message (one line of stdin), in bytes.
    pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
    /// Most messages in one batch; a longer one is refused whole.
    pub const MAX_BATCH: usize = 100;
    /// Longest free text ([`crate::schema::text`]), in characters.
    pub const MAX_TEXT: usize = 10_000;
    /// Longest name or code ([`crate::schema::name`]), in characters.
    pub const MAX_NAME: usize = 200;
    /// Longest path argument ([`crate::schema::path`]).
    pub const MAX_PATH: usize = 4_096;
}
