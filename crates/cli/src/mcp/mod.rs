//! `kalibr mcp`: a synchronous, newline-delimited JSON-RPC 2.0 MCP server on stdin/stdout.
//!
//! - [`rpc`]: pure framing and dispatch (one line in, at most one value out).
//! - [`tools`]: the tool registry (descriptions, input schemas, strict argument parsing).
//! - [`exec`]: the mapping from a validated call to `kalibr-core`.
//! - this module: the blocking loop. stdout carries only JSON-RPC lines; diagnostics go to
//!   stderr; EOF on stdin ends the session.

mod exec;
mod rpc;
mod tools;

use std::io::{self, BufRead, Write};
use std::path::Path;

use self::exec::{CallConfig, ConfigSnapshot, ToolOutput, execute, load_config};
use self::tools::ToolCall;

/// Serve the repository at `repo` on the process's stdin/stdout until stdin closes.
pub fn serve(repo: &Path) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    run(
        stdin.lock(),
        stdout.lock(),
        || load_config(repo),
        |call, config| execute(repo, call, config),
    )
}

/// The loop, over any reader and writer. A message is never able to end the session: only
/// EOF or an I/O failure does.
fn run<R, W, L, F>(mut input: R, mut output: W, mut load: L, mut exec: F) -> io::Result<()>
where
    R: BufRead,
    W: Write,
    L: FnMut() -> ConfigSnapshot,
    F: FnMut(ToolCall, &mut CallConfig<'_>) -> ToolOutput,
{
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if input.read_until(b'\n', &mut raw)? == 0 {
            return Ok(());
        }
        let response = match std::str::from_utf8(&raw) {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => rpc::handle_line(line.trim(), &mut load, &mut exec),
            // Not UTF-8, so not JSON: the same parse error as any other malformed line.
            Err(err) => Some(rpc::parse_error(&err.to_string())),
        };
        if let Some(response) = response {
            // `Value` renders on one line: control characters in strings are escaped.
            writeln!(output, "{response}")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use kalibr_core::config::ProjectConfig;
    use serde_json::{Value, json};

    use super::*;

    fn session(input: &[u8]) -> Vec<Value> {
        let mut out = Vec::new();
        let exec = |_: ToolCall, _: &mut CallConfig<'_>| ToolOutput {
            payload: json!({}),
            is_error: false,
        };
        let load = || Ok(ProjectConfig::default());
        assert!(run(Cursor::new(input.to_vec()), &mut out, load, exec).is_ok());
        String::from_utf8_lossy(&out)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}")))
            .collect()
    }

    #[test]
    fn one_response_line_per_request_in_order_and_blank_lines_are_skipped() {
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n  \r\n\
            {\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\
            {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\r\n";
        let responses = session(input);
        let ids: Vec<&Value> = responses.iter().map(|r| &r["id"]).collect();
        assert_eq!(ids, [&json!(1), &json!(2)]);
    }

    #[test]
    fn a_bad_line_is_answered_and_the_session_continues() {
        // Malformed JSON, then invalid UTF-8, then a valid request without a final newline.
        let mut input = b"{broken\n".to_vec();
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"\xff\xfe\"}\n");
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}");
        let responses = session(&input);
        assert_eq!(responses.len(), 3);
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[1]["error"]["code"], -32700);
        assert_eq!(responses[2]["result"], json!({}));
    }

    #[test]
    fn eof_ends_the_session_cleanly() {
        assert!(session(b"").is_empty());
    }

    #[test]
    fn a_write_failure_ends_the_session_with_the_error() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let exec = |_: ToolCall, _: &mut CallConfig<'_>| ToolOutput::error("unused");
        let load = || Ok(ProjectConfig::default());
        let input = Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_vec());
        let result = run(input, Broken, load, exec);
        assert_eq!(
            result.err().map(|e| e.kind()),
            Some(io::ErrorKind::BrokenPipe)
        );
    }
}
