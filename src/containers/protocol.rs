//! Wire format shared by the shim and the mapping broker.
//!
//! Requests are single-line JSON objects:
//! `{"kind":"uid","pid":123,"ranges":[{"inner":0,"outer":1000,"count":1}]}`.
//! Responses are `OK\n` or `ERR <message>\n`.

use std::io::{self, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

pub(super) const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const MAX_REQUEST_BYTES: usize = 32 * 1024;
pub(super) const MAX_RESPONSE_BYTES: usize = 2048;
// Linux supports at most 340 map lines, with a write smaller than a page.
pub(super) const MAX_MAP_LINES: usize = 340;
pub(super) const MAX_MAP_BYTES: usize = 4095;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum IdKind {
    Uid,
    Gid,
}

impl IdKind {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Uid => "uid",
            Self::Gid => "gid",
        }
    }

    pub(crate) fn shim_name(self) -> &'static str {
        match self {
            Self::Uid => "newuidmap",
            Self::Gid => "newgidmap",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IdRange {
    pub(crate) inner: u32,
    pub(crate) outer: u32,
    pub(crate) count: u32,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MapRequest {
    pub(crate) kind: IdKind,
    pub(crate) pid: u32,
    pub(crate) ranges: Vec<IdRange>,
}

pub(crate) fn parse_request(request: &str) -> Result<MapRequest> {
    let request: MapRequest = serde_json::from_str(request).context("invalid mapping request")?;
    validate_request(&request)?;
    Ok(request)
}

pub(crate) fn format_request(request: &MapRequest) -> Result<String> {
    let mut line = serde_json::to_string(request).context("cannot encode mapping request")?;
    line.push('\n');
    Ok(line)
}

pub(super) fn validate_request(request: &MapRequest) -> Result<()> {
    if request.pid == 0 {
        bail!("PID must be greater than zero");
    }
    if request.ranges.is_empty() {
        bail!("expected at least one mapping");
    }
    if request.ranges.len() > MAX_MAP_LINES {
        bail!("too many mapping ranges (maximum {MAX_MAP_LINES})");
    }
    if request.ranges.iter().any(|range| range.count == 0) {
        bail!("mapping COUNT must be greater than zero");
    }
    Ok(())
}

/// Read one newline-terminated frame, without waiting for the peer to close.
/// Both the byte budget and the deadline apply to the entire frame.
pub(super) fn read_frame(
    mut stream: &UnixStream,
    limit: usize,
    deadline: Instant,
) -> Result<String> {
    let mut buffer = [0; 1024];
    let mut frame = Vec::new();
    loop {
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        let chunk = match stream.read(&mut buffer) {
            Ok(0) => bail!("connection closed before the end of the broker message"),
            Ok(n) => &buffer[..n],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(socket_error(error)),
        };
        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let end = newline.unwrap_or(chunk.len());
        if frame.len() + end > limit {
            bail!("broker message exceeds {limit} bytes");
        }
        frame.extend_from_slice(&chunk[..end]);
        if newline.is_some() {
            return String::from_utf8(frame).context("broker message is not UTF-8");
        }
    }
}

pub(super) fn write_frame(
    mut stream: &UnixStream,
    mut line: &[u8],
    deadline: Instant,
) -> Result<()> {
    while !line.is_empty() {
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        match stream.write(line) {
            Ok(0) => bail!("connection closed while writing the broker message"),
            Ok(n) => line = &line[n..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(socket_error(error)),
        }
    }
    Ok(())
}

fn remaining(deadline: Instant) -> Result<Duration> {
    let time = deadline.saturating_duration_since(Instant::now());
    if time.is_zero() {
        bail!("broker exchange timed out");
    }
    Ok(time)
}

fn socket_error(error: io::Error) -> anyhow::Error {
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => anyhow!("broker exchange timed out"),
        _ => error.into(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn reads_complete_frame_without_waiting_for_eof() {
        let (reader, writer) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + EXCHANGE_TIMEOUT;
        write_frame(&writer, b"OK\n", deadline).unwrap();
        assert_eq!(read_frame(&reader, 2, deadline).unwrap(), "OK");
    }

    #[test]
    fn rejects_oversized_and_incomplete_frames() {
        let (reader, writer) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + EXCHANGE_TIMEOUT;
        write_frame(&writer, b"hello\n", deadline).unwrap();
        let error = read_frame(&reader, 4, deadline).unwrap_err();
        assert!(error.to_string().contains("exceeds"));

        let (reader, writer) = UnixStream::pair().unwrap();
        write_frame(&writer, b"hello", deadline).unwrap();
        drop(writer);
        let error = read_frame(&reader, 5, deadline).unwrap_err();
        assert!(error.to_string().contains("closed"));
    }

    #[test]
    fn partial_frame_times_out_even_with_the_peer_still_connected() {
        let (reader, writer) = UnixStream::pair().unwrap();
        write_frame(&writer, b"O", Instant::now() + EXCHANGE_TIMEOUT).unwrap();
        let deadline = Instant::now() + Duration::from_millis(25);
        let error = read_frame(&reader, 2, deadline).unwrap_err();
        assert!(error.to_string().contains("timed out"));
    }
}
