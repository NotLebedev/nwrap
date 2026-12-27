//! Unprivileged `newuidmap`/`newgidmap` shim.
//!
//! Runs as the payload user, parses the standard command-line interface, and
//! forwards one mapping request to the broker over the sandbox Unix socket.

use std::ffi::{OsStr, OsString};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};

use super::SOCKET_PATH;
use super::protocol::{
    EXCHANGE_TIMEOUT, IdKind, IdRange, MAX_MAP_LINES, MAX_RESPONSE_BYTES, MapRequest,
    format_request, read_frame, validate_request, write_frame,
};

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
    let request = parse_mapper_args(kind, args)?;
    let deadline = Instant::now() + EXCHANGE_TIMEOUT;
    let stream = connect_to_broker()
        .with_context(|| format!("cannot contact the mapping broker at {SOCKET_PATH}"))?;
    let line = format_request(&request)?;
    write_frame(&stream, line.as_bytes(), deadline)
        .context("cannot send mapping request to the mapping broker")?;
    let response = read_frame(&stream, MAX_RESPONSE_BYTES, deadline)
        .context("cannot read mapping response from the mapping broker")?;
    if response == "OK" {
        return Ok(());
    }
    if let Some(message) = response.strip_prefix("ERR ") {
        bail!("{message}");
    }
    bail!("unexpected broker response: {response}");
}

fn parse_mapper_args(kind: IdKind, mut args: impl Iterator<Item = OsString>) -> Result<MapRequest> {
    let pid = args.next().context("missing PID")?;
    let pid = parse_number(&pid, "PID")?;
    let mut ranges = Vec::new();
    while let Some(inner) = args.next() {
        if ranges.len() == MAX_MAP_LINES {
            bail!("too many mapping ranges (maximum {MAX_MAP_LINES})");
        }
        let (Some(outer), Some(count)) = (args.next(), args.next()) else {
            bail!("mapping arguments must be INNER OUTER COUNT triples");
        };
        ranges.push(IdRange {
            inner: parse_number(&inner, "ID")?,
            outer: parse_number(&outer, "ID")?,
            count: parse_number(&count, "COUNT")?,
        });
    }
    let request = MapRequest { kind, pid, ranges };
    validate_request(&request)?;
    Ok(request)
}

fn parse_number(arg: &OsStr, field: &str) -> Result<u32> {
    let arg = arg.to_str().context("arguments must be valid UTF-8")?;
    arg.parse()
        .with_context(|| format!("invalid {field} `{arg}`"))
}

fn connect_to_broker() -> Result<UnixStream> {
    // On Linux a nonblocking Unix connect fails immediately if the listener's
    // queue is full. Switch back to blocking I/O once connected, for deadlines.
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    connect(&fd, &SocketAddrUnix::new(SOCKET_PATH)?)?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_mapping_triples_in_order() {
        let args = ["123", "0", "1000", "1", "1", "100000", "65536"];
        let request = parse_mapper_args(IdKind::Gid, args.into_iter().map(OsString::from)).unwrap();
        assert_eq!(request.kind, IdKind::Gid);
        assert_eq!(request.pid, 123);
        assert_eq!(
            request.ranges,
            [
                IdRange {
                    inner: 0,
                    outer: 1000,
                    count: 1,
                },
                IdRange {
                    inner: 1,
                    outer: 100_000,
                    count: 65536,
                },
            ]
        );
    }

    #[test]
    fn rejects_invalid_mapper_args() {
        for (args, expected) in [
            (&[][..], "missing PID"),
            (&["x"][..], "invalid PID"),
            (&["0", "0", "1", "1"][..], "PID must be greater than zero"),
            (&["1"][..], "expected at least one mapping"),
            (&["1", "0", "1000"][..], "triples"),
            (&["1", "0", "1000", "0"][..], "COUNT must be greater"),
            (&["1", "0", "x", "1"][..], "invalid ID"),
        ] {
            let args = args.iter().map(OsString::from);
            let error = parse_mapper_args(IdKind::Uid, args).unwrap_err();
            assert!(error.to_string().contains(expected), "{error:#}");
        }
    }

    #[test]
    fn accepts_the_maximum_number_of_ranges_but_rejects_extra_arguments() {
        let args = || {
            std::iter::once("123")
                .chain(std::iter::repeat_n(["0", "1000", "1"], MAX_MAP_LINES).flatten())
                .map(OsString::from)
        };
        let request = parse_mapper_args(IdKind::Uid, args()).unwrap();
        assert_eq!(request.ranges.len(), MAX_MAP_LINES);
        let extra = args().chain([OsString::from("1")]);
        let error = parse_mapper_args(IdKind::Uid, extra).unwrap_err();
        assert!(error.to_string().contains("too many mapping ranges"));
    }
}
