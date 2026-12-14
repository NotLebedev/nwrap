//! Host identity and subordinate ID ranges.
//!
//! The sandbox gets its own user namespace: container root maps to one
//! subordinate ID from `/etc/subuid` and `/etc/subgid`, while the container user
//! maps to the invoking user. Activation can therefore change what it owns
//! inside the sandbox, but the payload never holds host privileges: it cannot
//! modify host root-owned files and cannot undo what activation did.

use std::path::PathBuf;
use std::{env, fs};

use crate::error::{Error, Result};

/// The invoking user. The same numeric UID and GID are valid inside the
/// sandbox, so files on bind mounts keep their owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub uid: u32,
    pub gid: u32,
    pub name: String,
}

/// The first subordinate ID of the user's ranges: what container root maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubIds {
    pub uid: u32,
    pub gid: u32,
}

/// Read the invoking identity. `/proc/self/status` is authoritative for the
/// IDs; the name is only needed to find the subordinate ranges.
pub fn current() -> Result<Identity> {
    let status = fs::read_to_string("/proc/self/status")
        .map_err(|error| Error::from_io("cannot read /proc/self/status", &error))?;
    let uid = id_field(&status, "Uid:")?;
    let gid = id_field(&status, "Gid:")?;
    if uid == 0 {
        return Err(Error::new(
            "nwrap must run as the unprivileged user that owns the workspace, not as root",
        ));
    }
    let passwd = fs::read_to_string("/etc/passwd")
        .map_err(|error| Error::from_io("cannot read /etc/passwd", &error))?;
    let name = passwd_name(&passwd, uid).ok_or_else(|| {
        Error::new(format!(
            "no entry for uid {uid} in /etc/passwd, so the subordinate ID range cannot be found"
        ))
    })?;
    Ok(Identity { uid, gid, name })
}

/// The first ID of the invoking user's subordinate ranges.
pub fn subordinate(identity: &Identity) -> Result<SubIds> {
    let uid = subordinate_range("/etc/subuid", identity, identity.uid)?;
    let gid = subordinate_range("/etc/subgid", identity, identity.gid)?;
    Ok(SubIds {
        uid: uid.start,
        gid: gid.start,
    })
}

/// `unshare` writes the maps through `newuidmap`/`newgidmap`; both must be
/// privileged (setuid root or, as Determinate Nix ships them, carrying
/// `cap_setuid`/`cap_setgid` file capabilities) or the mapping fails.
pub fn ensure_helpers() -> Result<()> {
    for helper in ["newuidmap", "newgidmap"] {
        if find_on_path(helper).is_none() {
            return Err(Error::new(format!(
                "{helper} is not on PATH; nwrap needs the privileged helper \
                 (security.wrappers.{helper} on NixOS)"
            )));
        }
    }
    Ok(())
}

fn id_field(status: &str, key: &str) -> Result<u32> {
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .and_then(|value| value.split_whitespace().next())
        .ok_or_else(|| Error::new(format!("{key} is missing from /proc/self/status")))?;
    value
        .parse()
        .map_err(|_| Error::new(format!("cannot parse {key} in /proc/self/status")))
}

fn passwd_name(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        fields.next()?; // password
        let entry_uid = fields.next()?.parse::<u32>().ok()?;
        (entry_uid == uid).then(|| name.to_string())
    })
}

/// Lines are `name:start:count`. A range without room cannot map anything, so
/// it is treated like a missing one; a range that would overlap the invoking ID
/// is refused, because the payload would share its owner.
fn subordinate_range(path: &str, identity: &Identity, id: u32) -> Result<Range> {
    let contents = fs::read_to_string(path)
        .map_err(|error| Error::from_io(&format!("cannot read {path}"), &error))?;
    let range = range_from(&contents, &identity.name).ok_or_else(|| {
        Error::new(format!(
            "no subordinate ID for `{}` in {path}; add `{}:100000:65536` to {path}",
            identity.name, identity.name
        ))
    })?;
    if range.contains(id) {
        return Err(Error::new(format!(
            "the subordinate range {}:{} in {path} starts at the invoking id {id}; \
             it would map container root to a file owner the payload can change",
            range.start, range.count
        )));
    }
    Ok(range)
}

/// A `start:count` pair from one of the subordinate ID files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    start: u32,
    count: u32,
}

impl Range {
    fn contains(self, id: u32) -> bool {
        self.start <= id && id - self.start < self.count
    }
}

fn range_from(contents: &str, name: &str) -> Option<Range> {
    contents.lines().find_map(|line| {
        if line.starts_with('#') {
            return None;
        }
        let mut fields = line.split(':');
        let entry = fields.next()?;
        // A leading `!` denies the range; it cannot grant one.
        if entry.starts_with('!') || entry != name {
            return None;
        }
        let start = fields.next()?.parse::<u32>().ok()?;
        let count = fields.next()?.trim().parse::<u32>().ok()?;
        if count == 0 {
            return None;
        }
        start.checked_add(count)?;
        Some(Range { start, count })
    })
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    env::split_paths(&env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    const STATUS: &str = "Name:\tnwrap\nUid:\t1000\t1000\t1000\t1000\nGid:\t100\t100\t100\t100\n";

    #[test]
    fn ids_come_from_the_first_status_field() {
        assert_eq!(id_field(STATUS, "Uid:").ok(), Some(1000));
        assert_eq!(id_field(STATUS, "Gid:").ok(), Some(100));
    }

    #[test]
    fn a_missing_field_is_an_error() {
        assert!(id_field(STATUS, "Groups:").is_err());
    }

    #[test]
    fn names_are_found_by_uid() {
        let passwd =
            "root:x:0:0:root:/root:/bin/bash\nartemiy:x:1000:100:/home/artemiy:/bin/bash\n";
        assert_eq!(passwd_name(passwd, 1000).as_deref(), Some("artemiy"));
        assert_eq!(passwd_name(passwd, 4242), None);
    }

    #[test]
    fn the_first_subordinate_range_wins() {
        let contents = "# comment\nartemiy:100000:65536\nartemiy:200000:1\nother:300000:65536\n";
        assert_eq!(
            range_from(contents, "artemiy").map(|range| range.start),
            Some(100_000)
        );
    }

    #[test]
    fn empty_and_foreign_ranges_are_ignored() {
        let contents = "artemiy:100000:0\nother:300000:65536\n";
        assert_eq!(range_from(contents, "artemiy"), None);
        assert_eq!(range_from("", "artemiy"), None);
    }
    #[test]
    fn denied_and_overflowing_ranges_do_not_count() {
        assert_eq!(range_from("!artemiy:100000:65536\n", "artemiy"), None);
        assert_eq!(range_from("artemiy:4294967000:1000\n", "artemiy"), None);
    }

    #[test]
    fn ranges_know_which_ids_they_own() {
        let range = Range {
            start: 100_000,
            count: 65_536,
        };
        assert!(range.contains(100_000));
        assert!(range.contains(165_535));
        assert!(!range.contains(165_536));
        assert!(!range.contains(99_999));
    }
}
