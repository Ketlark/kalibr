use std::ffi::OsString;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use kalibr_core::SCHEMA_VERSION;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Envelope<T: Serialize> {
    pub schema_version: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl<T: Serialize> Envelope<T> {
    pub fn ok(data: T) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            ok: true,
            data: Some(data),
            error: None,
        }
    }
}

impl Envelope<()> {
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            ok: false,
            data: None,
            error: Some(message.into()),
        }
    }
}

/// Set when any stdout write fails. Handlers keep their `io::Result` signatures (and may discard
/// them); `main` reads this flag after `run` so a lost envelope can never exit `0`.
static OUTPUT_FAILED: AtomicBool = AtomicBool::new(false);

/// Whether a stdout write failed during this process.
pub fn output_failed() -> bool {
    OUTPUT_FAILED.load(Ordering::SeqCst)
}

fn record<T>(result: io::Result<T>) -> io::Result<T> {
    if result.is_err() {
        OUTPUT_FAILED.store(true, Ordering::SeqCst);
    }
    result
}

pub fn write_json<T: Serialize>(value: &Envelope<T>) -> io::Result<()> {
    let mut out = io::stdout().lock();
    record(
        serde_json::to_writer_pretty(&mut out, value)
            .map_err(io::Error::other)
            .and_then(|()| writeln!(out))
            .and_then(|()| out.flush()),
    )
}

pub fn write_line(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    record(writeln!(out, "{text}").and_then(|()| out.flush()))
}

/// Diagnostics channel: failures are returned but deliberately not recorded, so reporting a
/// stdout failure on a broken stderr cannot loop.
pub fn write_err_line(text: &str) -> io::Result<()> {
    let mut err = io::stderr().lock();
    writeln!(err, "{text}")
}

/// Whether `--json` appears among the raw arguments before a literal `--` (program name excluded).
pub fn wants_json(args: impl IntoIterator<Item = OsString>) -> bool {
    args.into_iter()
        .skip(1)
        .take_while(|arg| arg != "--")
        .any(|arg| arg == "--json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn wants_json_detects_flag_in_any_position() {
        assert!(wants_json(args(&["kalibr", "--json", "show"])));
        assert!(wants_json(args(&["kalibr", "gate", "--base", "--json"])));
    }

    #[test]
    fn wants_json_ignores_flag_after_double_dash_and_program_name() {
        assert!(!wants_json(args(&["kalibr", "show", "--", "--json"])));
        assert!(!wants_json(args(&["--json"])));
        assert!(!wants_json(args(&["kalibr", "show"])));
    }
}
