//! Unprivileged `newuidmap`/`newgidmap` shim.
//!
//! Runs as the payload user, parses the standard command-line interface, and
//! forwards one mapping request to the broker over the sandbox Unix socket.

use std::ffi::{OsStr, OsString};
use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};

use super::SOCKET_PATH;
use super::protocol::{IdKind, MapRequest, format_request, parse_pid_and_ranges};

pub fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let kind = match Path::new(&argv0).file_name().and_then(OsStr::to_str) {
        Some("newuidmap") => IdKind::Uid,
        Some("newgidmap") => IdKind::Gid,
        _ => {
            eprintln!("nwrap-shim: invoke as newuidmap or newgidmap");
            return ExitCode::from(1);
        }
    };
    match shim(kind, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}: {error:#}", kind.shim_name());
            ExitCode::from(1)
        }
    }
}

fn shim(kind: IdKind, args: impl Iterator<Item = OsString>) -> Result<()> {
    let values = args
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow!("arguments must be valid UTF-8"))
        })
        .collect::<Result<Vec<_>>>()?;
    let (pid, ranges) = parse_pid_and_ranges(values.iter().map(String::as_str))?;
    let request = MapRequest { kind, pid, ranges };
    let stream = UnixStream::connect(SOCKET_PATH)
        .with_context(|| format!("cannot contact the mapping broker at {SOCKET_PATH}"))?;
    let line = format_request(&request)?;
    (&stream)
        .write_all(line.as_bytes())
        .context("cannot send mapping request to the mapping broker")?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .context("cannot finish mapping request")?;

    let mut response = String::new();
    (&stream)
        .read_to_string(&mut response)
        .context("cannot read mapping response from the mapping broker")?;

    if response == "OK\n" {
        return Ok(());
    }
    if let Some(message) = response.strip_prefix("ERR ") {
        bail!("{}", message.trim_end());
    }
    if response.is_empty() {
        bail!("mapping broker closed the connection without a response");
    }
    bail!("unexpected broker response: {}", response.trim_end());
}
