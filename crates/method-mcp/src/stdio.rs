//! Messages in and out: one JSON value per line, read on a thread so a cancellation is seen
//! while a request runs.

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc;

use serde_json::Value;

use crate::limits;
use crate::server::{PARSE_ERROR, RpcError, Server, error_response};
use crate::tool::Refusal;

/// Writes a line to stderr, or drops it if that fails. Not `eprintln!`, which panics when
/// stderr is closed: a log line must never cost a client its answer.
pub(crate) fn log(line: &str) {
    // One write, so lines from two threads don't mix.
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

/// One line of input.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    Message(Value),
    /// Not JSON, or too long: answered with a parse error.
    Invalid(String),
}

/// Where messages come from: a reader thread in real use, a list in tests.
pub trait Source {
    /// The next message, waiting for it; `None` once input has ended.
    fn next(&mut self) -> Option<Incoming>;
    /// A message that has already arrived, without waiting.
    fn ready(&mut self) -> Option<Incoming>;
}

impl Source for mpsc::Receiver<Incoming> {
    fn next(&mut self) -> Option<Incoming> {
        self.recv().ok()
    }
    fn ready(&mut self) -> Option<Incoming> {
        self.try_recv().ok()
    }
}

/// Messages given up front, all already arrived: for tests, an app's own included.
pub struct Scripted(pub VecDeque<Incoming>);

impl Source for Scripted {
    fn next(&mut self) -> Option<Incoming> {
        self.0.pop_front()
    }
    fn ready(&mut self) -> Option<Incoming> {
        self.0.pop_front()
    }
}

/// Reads one line of at most `max` bytes into `buf` (without the newline).
/// `Ok(None)` at the end of input; `Ok(Some(false))` for a line too long
/// (the rest of it is skipped).
pub fn read_line(
    r: &mut impl BufRead,
    max: usize,
    buf: &mut Vec<u8>,
) -> std::io::Result<Option<bool>> {
    buf.clear();
    let mut too_long = false;
    let mut any = false;
    loop {
        let available = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok(any.then_some(!too_long));
        }
        any = true;
        let (chunk, done) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (&available[..i], Some(i + 1)),
            None => (available, None),
        };
        if !too_long {
            if buf.len() + chunk.len() > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        let used = done.unwrap_or(chunk.len());
        r.consume(used);
        if done.is_some() {
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(!too_long));
        }
    }
}

/// Parses one line; `None` for a blank one.
pub fn parse_line(line: &[u8], ok: bool) -> Option<Incoming> {
    if !ok {
        return Some(Incoming::Invalid(format!(
            "Parse error: message longer than {} bytes",
            limits::MAX_MESSAGE_BYTES
        )));
    }
    if line.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    Some(match serde_json::from_slice::<Value>(line) {
        Ok(v) => Incoming::Message(v),
        Err(e) => Incoming::Invalid(format!("Parse error: {e}")),
    })
}

/// Reads `input` on a thread, line by line, so a cancellation can be seen
/// while a request runs. `server` is the name its stderr line starts with if
/// reading fails.
pub fn spawn_reader(
    server: &'static str,
    input: impl Read + Send + 'static,
) -> mpsc::Receiver<Incoming> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut r = BufReader::new(input);
        let mut buf = Vec::new();
        loop {
            match read_line(&mut r, limits::MAX_MESSAGE_BYTES, &mut buf) {
                Ok(None) => break,
                Ok(Some(ok)) => {
                    if let Some(m) = parse_line(&buf, ok)
                        && tx.send(m).is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    log(&format!("{server} mcp: stdin: {e}"));
                    break;
                }
            }
        }
    });
    rx
}

/// The id of a request, as text (for matching cancellations).
fn request_key(m: &Incoming) -> Option<String> {
    match m {
        Incoming::Message(Value::Object(o)) if o.contains_key("method") => {
            o.get("id").map(Value::to_string)
        }
        _ => None,
    }
}

/// The request a `notifications/cancelled` names, as text.
fn cancelled_key(m: &Incoming) -> Option<String> {
    match m {
        Incoming::Message(Value::Object(o))
            if o.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
                && !o.contains_key("id") =>
        {
            o.get("params")?.get("requestId").map(Value::to_string)
        }
        _ => None,
    }
}

/// Moves every message that has already arrived into `queue`, noting
/// cancellations of the running request (`current`) or of queued ones.
fn drain(
    source: &mut impl Source,
    queue: &mut VecDeque<Incoming>,
    current: Option<&str>,
    cancelled: &mut HashSet<String>,
) {
    while let Some(m) = source.ready() {
        if let Some(k) = cancelled_key(&m) {
            let pending = current == Some(k.as_str())
                || queue.iter().any(|q| request_key(q).as_deref() == Some(&k));
            if pending {
                cancelled.insert(k);
            }
        }
        queue.push_back(m);
    }
}

/// Serves messages from `source` until it ends, writing one response per
/// line to `out`.
pub fn run<C, E: Into<Refusal>>(
    mut server: Server<C, E>,
    mut source: impl Source,
    out: &mut impl Write,
) -> std::io::Result<()> {
    let mut queue: VecDeque<Incoming> = VecDeque::new();
    let mut cancelled: HashSet<String> = HashSet::new();
    loop {
        let msg = match queue.pop_front() {
            Some(m) => m,
            None => match source.next() {
                Some(m) => m,
                None => break,
            },
        };
        let key = request_key(&msg);
        drain(&mut source, &mut queue, key.as_deref(), &mut cancelled);
        if key.as_ref().is_some_and(|k| cancelled.remove(k)) {
            continue;
        }
        let response = match msg {
            Incoming::Message(v) => server.handle(v),
            Incoming::Invalid(e) => {
                Some(error_response(Value::Null, &RpcError::new(PARSE_ERROR, e)))
            }
        };
        drain(&mut source, &mut queue, key.as_deref(), &mut cancelled);
        if key.as_ref().is_some_and(|k| cancelled.remove(k)) {
            continue;
        }
        if let Some(r) = response {
            let mut line = serde_json::to_vec(&r).unwrap_or_default();
            line.push(b'\n');
            out.write_all(&line)?;
            out.flush()?;
        }
    }
    Ok(())
}
