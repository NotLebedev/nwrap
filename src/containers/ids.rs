//! Guest subordinate IDs come from the mappings already authorized on the host.

use std::fmt::Write as _;
use std::fs::{OpenOptions, Permissions};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

use anyhow::{Context, Result, bail};

use super::protocol::IdRange;

pub(super) const SUBUID: &str = "/etc/subuid";
pub(super) const SUBGID: &str = "/etc/subgid";

/// Keep the singleton self-map usable, but don't advertise it as subordinate.
/// Merge contiguous host IDs: util-linux can split the corresponding guest IDs
/// around the self-map.
fn guest_subids(name: &str, map: &[IdRange], self_id: u32) -> Result<String> {
    let self_map = IdRange {
        inner: self_id,
        outer: self_id,
        count: 1,
    };
    if !map.contains(&self_map) {
        bail!("outer namespace is missing the invoking user's self-map for ID {self_id}");
    }
    let mut ranges: Vec<_> = map.iter().filter(|range| **range != self_map).collect();
    ranges.sort_unstable_by_key(|range| range.outer);
    let mut output = String::new();
    let mut ranges = ranges.into_iter().peekable();
    while let Some(range) = ranges.next() {
        // Each kernel range has an exclusive end that fits in u32.
        let start = range.outer;
        let mut end = start + range.count;
        while let Some(next) = ranges.next_if(|next| next.outer == end) {
            end = next.outer + next.count;
        }
        writeln!(output, "{name}:{start}:{}", end - start)?;
    }
    if output.is_empty() {
        bail!("outer namespace has no usable subordinate IDs for {name}");
    }
    Ok(output)
}

pub(super) fn write_guest_ids(path: &str, name: &str, map: &[IdRange], self_id: u32) -> Result<()> {
    let data =
        guest_subids(name, map, self_id).with_context(|| format!("cannot prepare {path}"))?;
    // These paths are on the sandbox's private /etc. Never overwrite an existing
    // file or follow a symlink.
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o444)
        .open(path)
        .with_context(|| format!("cannot create {path}"))?;
    // Make the generated IDs readable under a restrictive caller umask too.
    file.set_permissions(Permissions::from_mode(0o444))
        .with_context(|| format!("cannot set permissions on {path}"))?;
    file.write_all(data.as_bytes())
        .with_context(|| format!("cannot write {path}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const fn range(inner: u32, outer: u32, count: u32) -> IdRange {
        IdRange {
            inner,
            outer,
            count,
        }
    }

    const SELF: IdRange = range(1000, 1000, 1);

    #[test]
    fn advertises_only_mapped_subordinate_ids_and_rejoins_split_ranges() {
        let map = [
            SELF,
            range(1001, 101_000, 64536),
            range(0, 100_000, 1000),
            range(65537, 200_000, 8),
        ];
        assert_eq!(
            guest_subids("alice", &map, 1000).unwrap(),
            "alice:100000:65536\nalice:200000:8\n"
        );
    }

    #[test]
    fn merges_ranges_through_the_highest_valid_id() {
        let last = u32::MAX - 1;
        let map = [SELF, range(1, last - 1, 1), range(2, last, 1)];
        assert_eq!(
            guest_subids("alice", &map, 1000).unwrap(),
            "alice:4294967293:2\n"
        );
    }

    #[test]
    fn requires_both_self_map_and_subordinate_ids() {
        assert!(guest_subids("alice", &[], 1000).is_err());
        assert!(guest_subids("alice", &[SELF], 1000).is_err());
    }
}
