//! Mount specifications: `HOST:CONTAINER[:ro|rw]` or `CONTAINER[:ro|rw]` for an
//! anonymous volume.
//!
//! The container path may itself contain colons, so the split is done from the
//! right: the last field is only treated as a mode when it is exactly `ro` or
//! `rw`.

use std::fmt;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    ReadWrite,
    ReadOnly,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadWrite => "rw",
            Self::ReadOnly => "ro",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A parsed mount. `host` stays exactly as the user wrote it so that warnings
/// can quote the original instead of an expanded path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub host: Option<String>,
    pub container: String,
    pub mode: Mode,
}

pub fn parse_spec(spec: &str) -> Result<Mount> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(Error::new("empty mount spec"));
    }
    let parts: Vec<&str> = spec.split(':').collect();
    let (body, mode) = match parts.split_last() {
        Some((last, rest)) if matches!(*last, "ro" | "rw") => {
            if rest.is_empty() {
                return Err(Error::new(format!(
                    "mount spec ({spec}) has a mode but no path"
                )));
            }
            let mode = if *last == "ro" {
                Mode::ReadOnly
            } else {
                Mode::ReadWrite
            };
            (rest, mode)
        }
        _ => (parts.as_slice(), Mode::ReadWrite),
    };

    match body {
        [] => Err(Error::new(format!("unparsable mount spec: ({spec})"))),
        [container] => {
            if container.is_empty() {
                return Err(Error::new(format!(
                    "empty container path in mount spec ({spec})"
                )));
            }
            Ok(Mount {
                host: None,
                container: (*container).to_string(),
                mode,
            })
        }
        [host, rest @ ..] => {
            if !(host.starts_with('/') || host.starts_with('~')) {
                return Err(Error::new(format!(
                    "host path in mount spec ({spec}) must be absolute or start with ~"
                )));
            }
            let container = rest.join(":");
            if container.is_empty() {
                return Err(Error::new(format!(
                    "empty container path in mount spec ({spec})"
                )));
            }
            Ok(Mount {
                host: Some((*host).to_string()),
                container,
                mode,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn parsed(spec: &str) -> Mount {
        match parse_spec(spec) {
            Ok(mount) => mount,
            Err(error) => unreachable!("expected {spec} to parse, got {error}"),
        }
    }

    #[test]
    fn host_and_container_default_to_read_write() {
        assert_eq!(
            parsed("~/.pi:/home/nixdev/.pi"),
            Mount {
                host: Some("~/.pi".to_string()),
                container: "/home/nixdev/.pi".to_string(),
                mode: Mode::ReadWrite,
            }
        );
    }

    #[test]
    fn explicit_read_only_mode() {
        assert_eq!(
            parsed("/data:/ro-view:ro"),
            Mount {
                host: Some("/data".to_string()),
                container: "/ro-view".to_string(),
                mode: Mode::ReadOnly,
            }
        );
    }

    #[test]
    fn container_path_may_contain_colons() {
        assert_eq!(
            parsed("/a:/b:c:ro"),
            Mount {
                host: Some("/a".to_string()),
                container: "/b:c".to_string(),
                mode: Mode::ReadOnly,
            }
        );
    }

    #[test]
    fn anonymous_volume_without_host() {
        assert_eq!(
            parsed("tmpvol:ro"),
            Mount {
                host: None,
                container: "tmpvol".to_string(),
                mode: Mode::ReadOnly,
            }
        );
    }

    #[test]
    fn relative_host_paths_are_rejected() {
        let error = parse_spec("relative/path:/x");
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("must be absolute")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn malformed_specs_are_rejected() {
        for spec in ["", "ro", "rw", "/a:", ":ro"] {
            assert!(parse_spec(spec).is_err(), "{spec:?} should not parse");
        }
    }
}
