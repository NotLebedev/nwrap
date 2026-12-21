//! Host identity and user-namespace helpers.
//!
//! The sandbox gets its own user namespace: `unshare --map-auto` maps container
//! root through the invoking user's subordinate-ID allocation, while explicit
//! mappings preserve the invoking UID and GID for bind-mounted files.

use anyhow::{Result, bail};

/// The invoking user. The same numeric UID and GID are valid inside the
/// sandbox, so files on bind mounts keep their owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub uid: u32,
    pub gid: u32,
    pub name: String,
}

/// Read the invoking identity. The user name is cosmetic (numeric fallback
/// covers hosts without a matching NSS entry).
pub fn current() -> Result<Identity> {
    let uid = uzers::get_current_uid();
    let gid = uzers::get_current_gid();
    if uid == 0 {
        bail!("nwrap must run as the unprivileged user that owns the workspace, not as root");
    }
    let name = uzers::get_current_username()
        .and_then(|name| name.into_string().ok())
        .unwrap_or_else(|| uid.to_string());
    Ok(Identity { uid, gid, name })
}

/// `unshare` writes the maps through `newuidmap`/`newgidmap`; both must be
/// privileged (setuid root or, as Determinate Nix ships them, carrying
/// `cap_setuid`/`cap_setgid` file capabilities) or the mapping fails.
pub fn ensure_helpers() -> Result<()> {
    for helper in ["newuidmap", "newgidmap"] {
        if which::which(helper).is_err() {
            bail!(
                "{helper} is not on PATH; nwrap needs the privileged helper \
                 (security.wrappers.{helper} on NixOS)"
            );
        }
    }
    Ok(())
}
