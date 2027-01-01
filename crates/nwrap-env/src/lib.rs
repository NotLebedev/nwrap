//! Environment policy shared by the launcher and sandbox entrypoint.

const CA_BUNDLE: &str = env!("NWRAP_CA_BUNDLE");

/// Set by `nwrap-enter` after activation, before the daemon check and payload.
pub const FIXED_ENV: &[(&str, &str)] = &[
    ("NIX_REMOTE", "daemon"),
    (
        "NIX_DAEMON_SOCKET_PATH",
        "/nix/var/nix/daemon-socket/socket",
    ),
    ("NIX_CONFIG", "experimental-features = nix-command flakes"),
    ("SSL_CERT_FILE", CA_BUNDLE),
    ("NIX_SSL_CERT_FILE", CA_BUNDLE),
    ("NODE_EXTRA_CA_CERTS", CA_BUNDLE),
    ("TMPDIR", "/tmp"),
    // Prevent host session setup from replacing PATH in interactive shells.
    ("__NIXOS_SET_ENVIRONMENT_DONE", "1"),
    ("__NIX_DARWIN_SET_ENVIRONMENT_DONE", "1"),
    ("__HM_SESS_VARS_SOURCED", "1"),
];

/// Neither launcher-owned names nor fixed payload values may be supplied by users.
#[must_use]
pub fn is_reserved(key: &str) -> bool {
    matches!(
        key,
        "PATH" | "HOME" | "NWRAP_UID" | "NWRAP_GID" | "NWRAP_USER"
    ) || FIXED_ENV.iter().any(|&(name, _)| name == key)
}
