//! The CLI owns one stdout stream for the lifetime of the process.
//! Keep output failures separate from filesystem and transport errors.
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

pub(crate) fn print(args: std::fmt::Arguments<'_>) {
    if FAILURE.get().is_none() {
        let _ = Stdout.write_fmt(args);
    }
}

pub(crate) fn finish(status: anyhow::Result<u8>) -> anyhow::Result<u8> {
    // Even an eight-byte source with no trailing newline can fail here.
    let _ = Stdout.flush();
    match FAILURE.get() {
        Some(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(0),
        Some(error) => anyhow::bail!("write stdout: {error}"),
        None => status,
    }
}
