//! The CLI owns one stdout stream for the lifetime of the process.
//! Keep output failures separate from filesystem and transport errors.
use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::OnceLock;

static FAILURE: OnceLock<io::Error> = OnceLock::new();

// A formatter can run inside an infallible callback. Remember the first
// failure for main, and let protocol writers stop on the original error.
pub(crate) struct Stdout;

fn checked<T>(result: io::Result<T>) -> io::Result<T> {
    result.inspect_err(|error| {
        if error.kind() != io::ErrorKind::Interrupted {
            FAILURE.get_or_init(|| io::Error::new(error.kind(), error.to_string()));
        }
    })
}

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        checked(io::stdout().write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        checked(io::stdout().flush())
    }
}

// A closed consumer cancels delivery only. The command can still fail a
// test, reject a draft or report a later input error. Preserve that result.
// Protocol writers above instead propagate closure to stop reading requests.
pub(crate) fn deliver<T>(result: io::Result<T>, discarded: T) -> io::Result<T> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(discarded),
        other => checked(other),
    }
}

pub(crate) fn print(args: std::fmt::Arguments<'_>) {
    if FAILURE.get().is_none() {
        let _ = deliver(io::stdout().write_fmt(args), ());
    }
}

pub(crate) fn finish(status: anyhow::Result<u8>) -> anyhow::Result<u8> {
    // Even an eight-byte source with no trailing newline can fail here.
    let _ = deliver(io::stdout().flush(), ());
    match FAILURE.get() {
        Some(error) if error.kind() == io::ErrorKind::BrokenPipe => status.or(Ok(0)),
        Some(error) => anyhow::bail!("write stdout: {error}"),
        None => status,
    }
}

// Test identifiers can contain controls. Keep the report data intact and
// escape those characters wherever an identifier appears on a logged line.
pub(crate) fn single_line(text: &str) -> Cow<'_, str> {
    let needs_escape = |ch: char| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}');
    if !text.chars().any(needs_escape) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if needs_escape(ch) {
            escaped.extend(ch.escape_debug());
        } else {
            escaped.push(ch);
        }
    }
    Cow::Owned(escaped)
}

// Compact JSON already escapes ASCII line breaks. Escape the remaining
// controls and Unicode line separators with JSON's four-digit syntax.
pub(crate) fn json_line(value: &serde_json::Value) -> String {
    let json = value.to_string();
    let mut line = String::with_capacity(json.len());
    for ch in json.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            line.push_str(&format!("\\u{:04x}", ch as u32));
        } else {
            line.push(ch);
        }
    }
    line
}

pub(crate) fn command_error(error: &anyhow::Error, hint: Option<&str>) -> u8 {
    eprintln!("error: {error:#}");
    if let Some(command) = hint {
        eprintln!("Try 'watt {command} --help' for usage and an example.");
    }
    2
}
