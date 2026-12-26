//! Wire format shared by the shim and the mapping broker.
//!
//! Requests are single-line JSON objects:
//! `{"kind":"uid","pid":123,"ranges":[{"inner":0,"outer":1000,"count":1}]}`.
//! Responses are `OK\n` or `ERR <message>\n`.

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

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

fn validate_request(request: &MapRequest) -> Result<()> {
    if request.pid == 0 {
        bail!("PID must be greater than zero");
    }
    if request.ranges.is_empty() {
        bail!("expected at least one mapping");
    }
    if request.ranges.iter().any(|range| range.count == 0) {
        bail!("mapping COUNT must be greater than zero");
    }
    Ok(())
}

pub(crate) fn parse_pid_and_ranges<'a>(
    mut tokens: impl Iterator<Item = &'a str>,
) -> Result<(u32, Vec<IdRange>)> {
    let pid = tokens
        .next()
        .ok_or_else(|| anyhow!("missing PID"))?
        .parse::<u32>()
        .context("invalid PID")?;
    if pid == 0 {
        bail!("PID must be greater than zero");
    }

    let values = tokens
        .map(|token| {
            token
                .parse::<u32>()
                .with_context(|| format!("invalid ID `{token}`"))
        })
        .collect::<Result<Vec<_>>>()?;
    if values.is_empty() {
        bail!("expected at least one INNER OUTER COUNT mapping");
    }
    let (chunks, remainder) = values.as_chunks::<3>();
    if !remainder.is_empty() {
        bail!("mapping arguments must be INNER OUTER COUNT triples");
    }
    let ranges = chunks
        .iter()
        .map(|chunk| IdRange {
            inner: chunk[0],
            outer: chunk[1],
            count: chunk[2],
        })
        .collect::<Vec<_>>();
    if ranges.iter().any(|range| range.count == 0) {
        bail!("mapping COUNT must be greater than zero");
    }
    Ok((pid, ranges))
}
