# method-mcp

A small Model Context Protocol server over stdio, so coding agents can use an app's own
tools: the JSON-RPC messages, the version negotiation (revisions 2024-11-05 to 2026-07-28),
the tool calls, cancellation and the input schemas. It joins the copies Method Budget, Method
Schedule and Method Reader each had, and answers as they did. Its only dependency is
`serde_json`.

## No file, network or process access

This crate can't open a file, use the network or start a program, **and none of that is to be
added**. Which files a client may reach is each app's decision, and the apps' rules differ on
purpose: one refuses relative paths and the others take them, one refuses to change a file
through a link and another allows it inside a root. A shared version would need a setting for
each rule, and one wrong setting would quietly widen what a client can reach. So the path
checks stay in the apps, beside the tools that use them. `tests/no_access.rs` fails if this
crate's code names any of it.

## Using it

An app implements `App` for its own settings type. That gives a `Setup`: its name and version,
its tools, the value they work with, and optionally resources and prompts. `Server::new` makes
the server and `run` answers messages until the input ends. The crate's documentation has a
whole example.

- **Errors.** A tool's error becomes a `Refusal`, whose `kind` clients see unchanged. An app
  that wants `?` to turn its engine's errors into tool errors keeps its own error type, with a
  `From` each way.
- **Resources and prompts** are plain functions and must be fixed text: their lists, and
  every resource, are marked as cacheable by anyone for an hour.
- **Read-only** hides every tool marked `mutating`, and refuses a call to one.

## Logs

The protocol goes out on the writer given to `run` and nowhere else. Logs go to stderr. Each
tool call writes one line: the server's name, the tool's, how it ended and the time taken,
never anything from a file. If a tool panics the client gets an internal error and the server
goes on; the program's own panic hook also prints the panic's message to stderr, as for any
panic, and that message is whatever the code that panicked put in it.

## Not limited

A message is at most 8 MiB, but the number waiting while a slow tool runs isn't capped.
