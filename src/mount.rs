//! Mount specifications: `HOST:CONTAINER[:ro|rw]`, or `CONTAINER[:rw]` for an
//! anonymous volume.
//!
//! Container paths are always absolute and may not contain colons. Host paths
//! are taken from config files, where they must be absolute, or from the
//! command line, where a relative path is resolved against the current
//! directory. `~` is never expanded here: it is a shell feature, so the shell
//! must have expanded it before the launcher sees the argument.
//!
//! The last field is only treated as a mode when it is exactly `ro` or `rw`.
//! An anonymous volume is an empty writable directory, so `CONTAINER:ro` is
//! rejected: there is no meaningful read-only empty directory.

use std::path::{Component, Path};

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

/// A parsed mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mount {
    /// `HOST:CONTAINER[:ro|rw]`; `host` keeps the resolved absolute path.
    Bind {
        host: String,
        container: String,
        mode: Mode,
    },
    /// `CONTAINER[:rw]`: an empty writable directory created in the sandbox.
    Anonymous { container: String },
}

impl Mount {
    /// Where the mount appears inside the sandbox.
    pub fn container(&self) -> &str {
        match self {
            Self::Bind { container, .. } | Self::Anonymous { container } => container,
        }
    }
}

fn resolve_host(host: &str, spec: &str, relative_base: Option<&Path>) -> Result<String> {
    if host.starts_with('~') {
        return Err(Error::new(format!(
            "paths with `~` are not allowed in specs: ({spec})"
        )));
    }

    let path = Path::new(host);
    if path.is_absolute() {
        return Ok(host.to_string());
    }

    match relative_base {
        Some(base) => Ok(base.join(path).to_string_lossy().into_owned()),
        None => Err(Error::new(format!(
            "non-absolute host path in mount spec ({spec})"
        ))),
    }
}

fn parse_container_path(container: &str, spec: &str) -> Result<String> {
    if container.is_empty() {
        return Err(Error::new(format!(
            "empty container path in mount spec ({spec})"
        )));
    }
    if !container.starts_with('/') {
        return Err(Error::new(format!(
            "non-absolute container path in mount spec ({spec})"
        )));
    }
    if Path::new(container)
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(Error::new(format!(
            "container path in mount spec ({spec}) may not contain `..`"
        )));
    }
    Ok(container.to_string())
}

pub fn parse_spec(spec: &str, relative_base: Option<&Path>) -> Result<Mount> {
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
        [container] => {
            let container = parse_container_path(container, spec)?;
            if mode == Mode::ReadOnly {
                return Err(Error::new(format!(
                    "anonymous volume in mount spec ({spec}) cannot be read-only; give a host path"
                )));
            }
            Ok(Mount::Anonymous { container })
        }
        [host, container] => {
            if host.is_empty() {
                return Err(Error::new(format!(
                    "empty host path in mount spec ({spec})"
                )));
            }
            let host = resolve_host(host, spec, relative_base)?;
            let container = parse_container_path(container, spec)?;
            Ok(Mount::Bind {
                host,
                container,
                mode,
            })
        }
        _ => Err(Error::new(format!(
            "mount spec ({spec}) has too many ':' separators; container paths may not contain ':'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use super::*;

    fn parsed(spec: &str) -> Mount {
        parse_spec(spec, None).expect("absolute spec should parse")
    }

    fn parsed_from(spec: &str, base: &str) -> Mount {
        parse_spec(spec, Some(Path::new(base))).expect("spec should parse")
    }

    fn bind(host: &str, container: &str, mode: Mode) -> Mount {
        Mount::Bind {
            host: host.to_string(),
            container: container.to_string(),
            mode,
        }
    }

    #[test]
    fn host_and_container_default_to_read_write() {
        assert_eq!(
            parsed("/home/nixdev/.pi:/home/nixdev/.pi"),
            bind("/home/nixdev/.pi", "/home/nixdev/.pi", Mode::ReadWrite)
        );
    }

    #[test]
    fn explicit_read_only_mode() {
        assert_eq!(
            parsed("/data:/ro-view:ro"),
            bind("/data", "/ro-view", Mode::ReadOnly)
        );
    }

    #[test]
    fn container_colons_are_rejected() {
        for spec in ["/a:/b:c", "/a:/b:c:ro"] {
            let error = parse_spec(spec, None);
            assert!(
                error
                    .as_ref()
                    .is_err_and(|error| error.to_string().contains("too many ':' separators")),
                "{spec:?}: unexpected result: {error:?}"
            );
        }
    }

    #[test]
    fn absolute_anonymous_volume() {
        assert_eq!(
            parsed("/tmpvol"),
            Mount::Anonymous {
                container: "/tmpvol".to_string(),
            }
        );
    }

    #[test]
    fn read_only_anonymous_volumes_are_rejected() {
        let error = parse_spec("/tmpvol:ro", None);
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("cannot be read-only")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn non_absolute_container_paths_are_rejected() {
        for spec in ["tmpvol:ro", "/a:b"] {
            let error = parse_spec(spec, None);
            assert!(
                error
                    .as_ref()
                    .is_err_and(|error| error.to_string().contains("non-absolute container path")),
                "{spec:?}: unexpected result: {error:?}"
            );
        }
    }

    #[test]
    fn parent_components_in_container_paths_are_rejected() {
        for spec in ["/a:/workspace/../outside", "/cache/../outside"] {
            let error = parse_spec(spec, None);
            assert!(
                error
                    .as_ref()
                    .is_err_and(|error| error.to_string().contains("may not contain `..`")),
                "{spec:?}: unexpected result: {error:?}"
            );
        }
    }
    #[test]
    fn relative_hosts_need_a_base() {
        for spec in ["data:/data", "./data:/data"] {
            assert!(
                parse_spec(spec, None).is_err(),
                "{spec:?} must not parse without a base"
            );
        }
    }

    #[test]
    fn relative_hosts_are_resolved_against_the_base() {
        let Mount::Bind { host, .. } = parsed_from("data:/data", "/work") else {
            panic!("expected a bind mount")
        };
        assert_eq!(host, "/work/data");

        let Mount::Bind { host, .. } = parsed_from("./data:/data", "/work") else {
            panic!("expected a bind mount")
        };
        assert_eq!(host, "/work/./data");
    }

    #[test]
    fn tilde_hosts_are_rejected() {
        for base in [None, Some(Path::new("/work"))] {
            let error = parse_spec("~/.pi:/home/nixdev/.pi", base);
            assert!(
                error
                    .as_ref()
                    .is_err_and(|error| error.to_string().contains('~')),
                "unexpected result: {error:?}"
            );
        }
    }

    #[test]
    fn empty_host_paths_are_rejected() {
        let error = parse_spec(":/x", None);
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("empty host path")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn malformed_specs_are_rejected() {
        for spec in ["", "ro", "rw", "/a:", ":ro"] {
            assert!(parse_spec(spec, None).is_err(), "{spec:?} should not parse");
        }
    }
}
