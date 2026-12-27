//! Optional rootless container runtime support.
//!
//! Enabled with `--containers`. This package owns the privileged
//! user-namespace mapping helper (`nwrap-helper`), the unprivileged
//! `newuidmap`/`newgidmap` shim (`nwrap-shim`), their wire protocol, and the
//! filtered subordinate-ID files mounted at `/etc/subuid` and `/etc/subgid`.

mod helper;
mod ids;
mod protocol;
mod shim;

pub use helper::main as helper_main;
pub use shim::main as shim_main;

// Runtime interface with the nwrap launcher.
const PROFILE_ENTRY: &str = "/run/nwrap/profile/enter";
const HELPER_ENTRY_FLAG: &str = "--entry";
const HELPER_PATH: &str = "/run/nwrap/helper";
const SHIM_PATH: &str = "/run/nwrap/shim";
const SHIM_DIR: &str = "/run/nwrap/bin";

const HELPER_BROKER_FLAG: &str = "--broker";
const SOCKET_PATH: &str = "/run/nwrap/newuidmap.sock";
