//! Per-guest subordinate ID files.
//!
//! The host's `/etc/subuid` and `/etc/subgid` list ranges for every account.
//! The sandbox only needs the invoking user's ranges, so we generate minimal
//! files and mount those instead of exposing the whole host account list.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use tempfile::TempDir;

use crate::userns::Identity;

/// Host paths of the generated guest `/etc/subuid` and `/etc/subgid` files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestIds {
    pub subuid: PathBuf,
    pub subgid: PathBuf,
}

/// Read the invoking user's subordinate ID ranges and write filtered copies
/// into a temporary directory that must outlive the sandbox launch.
pub fn prepare_guest_ids(identity: &Identity) -> Result<(TempDir, GuestIds)> {
    let dir = tempfile::Builder::new()
        .prefix("nwrap-subids.")
        .tempdir()
        .context("cannot create subordinate ID directory")?;
    let subuid_path = dir.path().join("subuid");
    let subgid_path = dir.path().join("subgid");
    write_filtered("/etc/subuid", &subuid_path, identity)
        .context("cannot prepare guest /etc/subuid")?;
    write_filtered("/etc/subgid", &subgid_path, identity)
        .context("cannot prepare guest /etc/subgid")?;
    Ok((
        dir,
        GuestIds {
            subuid: subuid_path,
            subgid: subgid_path,
        },
    ))
}

fn write_filtered(source: &str, destination: &Path, identity: &Identity) -> Result<()> {
    let text = match fs::read_to_string(source) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("cannot read {source}")),
    };
    let filtered = filter_subids(&text, identity)
        .with_context(|| format!("invalid subordinate ID file {source}"))?;
    fs::write(destination, filtered)
        .with_context(|| format!("cannot write {}", destination.display()))
}

fn filter_subids(text: &str, identity: &Identity) -> Result<String> {
    let numeric_owner = identity.uid.to_string();
    let mut output = String::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        let mut fields = line.split(':');
        let owner = fields.next().unwrap_or("").trim();
        if owner != identity.name && owner != numeric_owner {
            continue;
        }

        let line_number = index + 1;
        let Some(start) = fields.next() else {
            bail!("line {line_number}: missing start ID");
        };
        let Some(count) = fields.next() else {
            bail!("line {line_number}: missing count");
        };
        if fields.next().is_some() {
            bail!("line {line_number}: too many fields");
        }
        let start = start
            .trim()
            .parse::<u32>()
            .with_context(|| format!("line {line_number}: invalid start ID `{start}`"))?;
        let count = count
            .trim()
            .parse::<u32>()
            .with_context(|| format!("line {line_number}: invalid count `{count}`"))?;
        if count == 0 {
            bail!("line {line_number}: count must be greater than zero");
        }
        writeln!(&mut output, "{}:{start}:{count}", identity.name)
            .map_err(|error| anyhow!("cannot format subordinate ID entry: {error}"))?;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn identity() -> Identity {
        Identity {
            uid: 1000,
            gid: 100,
            name: "alice".to_owned(),
        }
    }

    #[test]
    fn keeps_only_the_invoking_users_ranges() {
        let text = "\
# comment
bob:200000:65536
alice:100000:65536 # inline comment
1000:150000:100
alice:300000:5

";
        assert_eq!(
            filter_subids(text, &identity()).expect("filter"),
            "alice:100000:65536\nalice:150000:100\nalice:300000:5\n"
        );
    }

    #[test]
    fn rejects_malformed_matching_entries() {
        for (text, needle) in [
            ("alice:100000\n", "missing count"),
            ("alice:100000:65536:extra\n", "too many fields"),
            ("alice:nope:65536\n", "invalid start ID"),
            ("alice:100000:nope\n", "invalid count"),
            ("alice:100000:0\n", "greater than zero"),
        ] {
            let error = filter_subids(text, &identity()).expect_err("malformed line");
            assert!(
                format!("{error:#}").contains(needle),
                "{needle:?} not in {error:#}"
            );
        }
    }
}
