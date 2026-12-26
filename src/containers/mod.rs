//! Optional rootless container runtime support.
//!
//! Enabled with `--containers`. The module owns everything that is only needed
//! when nested container runtimes run inside the sandbox: the privileged
//! user-namespace mapping helper (`nwrap-helper`), the unprivileged
//! `newuidmap`/`newgidmap` shim (`nwrap-shim`), their wire protocol, and the
//! filtered subordinate-ID files mounted at `/etc/subuid` and `/etc/subgid`.

pub mod helper;
pub mod shim;

mod ids;
mod protocol;

pub use ids::{GuestIds, prepare_guest_ids};

/// Path where the launcher mounts the privileged helper binary inside the sandbox.
pub const HELPER_PATH: &str = "/run/nwrap/helper";
/// First argument selecting entry-wrapper mode for `nwrap-helper`.
pub const HELPER_ENTRY_FLAG: &str = "--entry";
/// First argument selecting broker mode for `nwrap-helper`.
pub const HELPER_BROKER_FLAG: &str = "--broker";
/// Path where the launcher mounts the unprivileged shim binary.
pub const SHIM_PATH: &str = "/run/nwrap/shim";
/// Directory containing the `newuidmap`/`newgidmap` symlinks on the guest PATH.
pub const SHIM_DIR: &str = "/run/nwrap/bin";
/// Unix socket used by the shim to contact the mapping broker.
pub const SOCKET_PATH: &str = "/run/nwrap/newuidmap.sock";
