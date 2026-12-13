//! SIGINT handling.
//!
//! Ctrl-C reaches the whole foreground process group, `bwrap` included. The
//! launcher catches it while the sandbox runs so that the throwaway home still
//! gets cleaned up. A no-op handler is enough: `exec` resets caught signals to the
//! default disposition, so Ctrl-C keeps working inside the container, whereas
//! `SIG_IGN` would be inherited and disable it.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use signal_hook::SigId;
use signal_hook::consts::SIGINT;
use signal_hook::flag;

use crate::error::{Error, Result};

pub struct IgnoreSigint {
    id: SigId,
}

impl IgnoreSigint {
    pub fn install() -> Result<Self> {
        // The flag is never read: installing a handler is the whole point.
        let id = flag::register(SIGINT, Arc::new(AtomicBool::new(false))).map_err(|error| {
            Error::from_io("cannot ignore SIGINT while the sandbox runs", &error)
        })?;
        Ok(Self { id })
    }
}

impl Drop for IgnoreSigint {
    fn drop(&mut self) {
        // Drops our handler and restores the disposition that was in place
        // before `install`, unless someone else registered one meanwhile.
        signal_hook::low_level::unregister(self.id);
    }
}
