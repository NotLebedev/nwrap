//! Host identity and user-namespace helpers.
//!
//! The sandbox gets its own user namespace: `unshare --map-auto` maps container
//! root through the invoking user's subordinate-ID allocation, while explicit
//! mappings preserve the invoking UID and GID for bind-mounted files.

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

/// Read the invoking identity. `/proc/self/status` is authoritative for the
/// IDs. The name is only cosmetic; numeric fallback also supports hosts whose
/// users come from NSS rather than the local passwd file.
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
    let name = fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| passwd_name(&passwd, uid))
        .unwrap_or_else(|| uid.to_string());
    Ok(Identity { uid, gid, name })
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
}
