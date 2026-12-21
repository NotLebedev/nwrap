//! Bind mount specification parsing, source validation, and destination setup.
//!
//! Supported forms:
//! - `HOST:CONTAINER[:ro|rw]`
//! - `CONTAINER[:ro|rw]` (mounts the same host path at the same sandbox path)
//!
//! Container paths must be absolute, contain no `..`, and contain no `:`.
//! Host paths in config files must be absolute; CLI host paths may be relative
//! to the current working directory. `~` is never expanded (that is the shell's
//! job).

use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    ReadWrite,
    ReadOnly,
}

/// A parsed bind mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// Absolute host path.
    pub host: PathBuf,
    /// Absolute destination inside the sandbox.
    pub container: PathBuf,
    pub mode: Mode,
}

fn resolve_host(host: &str, spec: &str, relative_base: Option<&Path>) -> Result<PathBuf> {
    if host.starts_with('~') {
        bail!("paths with `~` are not allowed in specs: ({spec})");
    }
    let path = Path::new(host);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    match relative_base {
        Some(base) => Ok(base.join(path)),
        None => bail!("non-absolute host path in mount spec ({spec})"),
    }
}

fn parse_container_path(container: &str, spec: &str) -> Result<PathBuf> {
    if container.is_empty() {
        bail!("empty container path in mount spec ({spec})");
    }
    if !container.starts_with('/') {
        bail!("non-absolute container path in mount spec ({spec})");
    }
    let path = Path::new(container);
    if path.components().any(|c| c == Component::ParentDir) {
        bail!("container path in mount spec ({spec}) may not contain `..`");
    }
    Ok(path.to_path_buf())
}

pub fn parse_spec(spec: &str, relative_base: Option<&Path>) -> Result<Mount> {
    let spec = spec.trim();
    if spec.is_empty() {
        bail!("empty mount spec");
    }
    let parts: Vec<&str> = spec.split(':').collect();
    let (body, mode) = match parts.split_last() {
        Some((last, rest)) if matches!(*last, "ro" | "rw") => {
            if rest.is_empty() {
                bail!("mount spec ({spec}) has a mode but no path");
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
            Ok(Mount {
                host: container.clone(),
                container,
                mode,
            })
        }
        [host, container] => {
            if host.is_empty() {
                bail!("empty host path in mount spec ({spec})");
            }
            let host = resolve_host(host, spec, relative_base)?;
            let container = parse_container_path(container, spec)?;
            Ok(Mount {
                host,
                container,
                mode,
            })
        }
        _ => bail!(
            "mount spec ({spec}) has too many ':' separators; container paths may not contain ':'"
        ),
    }
}

struct MountBase {
    container: PathBuf,
    host: PathBuf,
    disposable: bool,
}

/// Verify that all host mount sources exist, create missing mount-point stubs
/// inside the disposable `sandbox_home`, and require existing matching mount
/// points when nesting inside real host mounts (`workspace` or earlier mounts).
///
/// Bubblewrap runs as container root (mapped to a subordinate ID), so letting
/// it create mount points would leave subordinate-UID-owned leftovers that the
/// invoking user cannot remove. Because `nwrap` never creates files or
/// directories outside its disposable home, nesting inside a real host mount
/// only works when the target path already exists with the same kind (directory
/// or file).
pub fn prepare(
    mounts: &[Mount],
    home: &Path,
    sandbox_home: &Path,
    workspace: &Path,
    workspace_target: &Path,
) -> Result<()> {
    let mut bases = vec![
        MountBase {
            container: home.to_path_buf(),
            host: sandbox_home.to_path_buf(),
            disposable: true,
        },
        MountBase {
            container: workspace_target.to_path_buf(),
            host: workspace.to_path_buf(),
            disposable: false,
        },
    ];

    if let Ok(relative) = workspace_target.strip_prefix(home)
        && !relative.as_os_str().is_empty()
    {
        create_disposable_mountpoint(&sandbox_home.join(relative), true)?;
    }

    for mount in mounts {
        let src_meta = fs::metadata(&mount.host)
            .with_context(|| format!("mount source is not accessible: {}", mount.host.display()))?;

        if let Some(base) = bases
            .iter()
            .filter(|base| mount.container.starts_with(&base.container))
            .max_by_key(|base| base.container.components().count())
        {
            let relative = mount
                .container
                .strip_prefix(&base.container)
                .unwrap_or(Path::new(""));
            let dest = base.host.join(relative);
            if base.disposable && !relative.as_os_str().is_empty() {
                create_disposable_mountpoint(&dest, src_meta.is_dir())?;
            } else {
                let dest_meta = fs::metadata(&dest).with_context(|| {
                    format!(
                        "mount destination {} does not exist inside mounted host path {}",
                        mount.container.display(),
                        base.container.display()
                    )
                })?;
                if dest_meta.is_dir() != src_meta.is_dir() {
                    bail!(
                        "mount source {} and destination {} must both be directories or both be files",
                        mount.host.display(),
                        mount.container.display()
                    );
                }
            }
        }

        // A later outer mount hides both its predecessors and any nested mounts.
        bases.retain(|base| !base.container.starts_with(&mount.container));
        bases.push(MountBase {
            container: mount.container.clone(),
            host: mount.host.clone(),
            disposable: false,
        });
    }

    Ok(())
}

fn create_disposable_mountpoint(host: &Path, is_dir: bool) -> Result<()> {
    if let Ok(meta) = fs::metadata(host) {
        if meta.is_dir() != is_dir {
            bail!(
                "mount destination {} already exists with a different file type",
                host.display()
            );
        }
        return Ok(());
    }
    let result = if is_dir {
        fs::create_dir_all(host)
    } else {
        host.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| {
                fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(host)
                    .map(|_| ())
            })
    };
    result.with_context(|| format!("cannot create mount destination {}", host.display()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn bind(host: &str, container: &str, mode: Mode) -> Mount {
        Mount {
            host: PathBuf::from(host),
            container: PathBuf::from(container),
            mode,
        }
    }

    fn assert_err<T: std::fmt::Debug>(result: &Result<T>, needle: &str) {
        assert!(
            result
                .as_ref()
                .is_err_and(|err| format!("{err:#}").contains(needle)),
            "expected error containing {needle:?}, got {result:?}"
        );
    }

    #[test]
    fn parses_valid_specs() {
        assert_eq!(
            parse_spec("/home/u/.pi:/home/u/.pi", None).unwrap(),
            bind("/home/u/.pi", "/home/u/.pi", Mode::ReadWrite)
        );
        assert_eq!(
            parse_spec("/data:/ro-view:ro", None).unwrap(),
            bind("/data", "/ro-view", Mode::ReadOnly)
        );
        assert_eq!(
            parse_spec("/tmpvol", None).unwrap(),
            bind("/tmpvol", "/tmpvol", Mode::ReadWrite)
        );
        assert_eq!(
            parse_spec("/tmpvol:ro", None).unwrap(),
            bind("/tmpvol", "/tmpvol", Mode::ReadOnly)
        );
        assert_eq!(
            parse_spec("data:/data", Some(Path::new("/work"))).unwrap(),
            bind("/work/data", "/data", Mode::ReadWrite)
        );
        assert_eq!(
            parse_spec("./data:/data", Some(Path::new("/work"))).unwrap(),
            bind("/work/./data", "/data", Mode::ReadWrite)
        );
    }

    #[test]
    fn rejects_invalid_specs() {
        for (spec, base, needle) in [
            ("", None, "empty mount spec"),
            ("ro", None, "mode but no path"),
            ("rw", None, "mode but no path"),
            (":ro", None, "empty container path"),
            ("/a:", None, "empty container path"),
            (":/x", None, "empty host path"),
            ("/a:/b:c", None, "too many ':' separators"),
            ("/a:/b:c:ro", None, "too many ':' separators"),
            ("tmpvol:ro", None, "non-absolute container path"),
            ("/a:b", None, "non-absolute container path"),
            ("/a:/workspace/../outside", None, "may not contain `..`"),
            ("/cache/../outside", None, "may not contain `..`"),
            ("data:/data", None, "non-absolute host path"),
            ("./data:/data", None, "non-absolute host path"),
            ("~/.pi:/home/u/.pi", None, "~"),
            ("~/.pi:/home/u/.pi", Some(Path::new("/work")), "~"),
        ] {
            assert_err(&parse_spec(spec, base), needle);
        }
    }

    #[test]
    fn prepare_fails_when_host_source_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let sandbox_home = root.path().join("home");
        let workspace = root.path().join("work");
        fs::create_dir_all(&sandbox_home).unwrap();
        fs::create_dir_all(&workspace).unwrap();

        let mounts = [Mount {
            host: root.path().join("missing"),
            container: PathBuf::from("/data"),
            mode: Mode::ReadWrite,
        }];
        let err = prepare(
            &mounts,
            Path::new("/home/u"),
            &sandbox_home,
            &workspace,
            Path::new("/workspace"),
        );
        assert_err(&err, "mount source is not accessible");
        assert!(!root.path().join("missing").exists());
    }

    #[test]
    fn prepare_creates_stubs_in_disposable_home() {
        let root = tempfile::tempdir().unwrap();
        let sandbox_home = root.path().join("home");
        let workspace = root.path().join("work");
        let dir_src = root.path().join("dir_src");
        let file_src = root.path().join("file_src");
        for dir in [&sandbox_home, &workspace, &dir_src] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(&file_src, "hello").unwrap();

        let mounts = [
            Mount {
                host: dir_src,
                container: PathBuf::from("/home/u/nested/dir"),
                mode: Mode::ReadWrite,
            },
            Mount {
                host: file_src,
                container: PathBuf::from("/home/u/nested/file"),
                mode: Mode::ReadOnly,
            },
        ];
        prepare(
            &mounts,
            Path::new("/home/u"),
            &sandbox_home,
            &workspace,
            Path::new("/home/u/projects/demo"),
        )
        .unwrap();
        assert!(sandbox_home.join("projects/demo").is_dir());
        assert!(sandbox_home.join("nested/dir").is_dir());
        assert!(sandbox_home.join("nested/file").is_file());
    }

    #[test]
    fn prepare_allows_shadowing_existing_host_targets_only() {
        let root = tempfile::tempdir().unwrap();
        let sandbox_home = root.path().join("home");
        let workspace = root.path().join("work");
        let dir_src = root.path().join("dir_src");
        let file_src = root.path().join("file_src");
        let outer = root.path().join("outer");
        for dir in [&sandbox_home, &workspace, &dir_src, &outer] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::create_dir_all(outer.join("existing_dir")).unwrap();
        fs::write(outer.join("existing_file"), "old").unwrap();
        fs::write(&file_src, "new").unwrap();

        let run = |mounts: &[Mount]| {
            prepare(
                mounts,
                Path::new("/home/u"),
                &sandbox_home,
                &workspace,
                Path::new("/workspace"),
            )
        };

        // Existing targets inside a real host mount (even :ro) may be shadowed.
        run(&[
            Mount {
                host: outer.clone(),
                container: PathBuf::from("/outer"),
                mode: Mode::ReadOnly,
            },
            Mount {
                host: dir_src.clone(),
                container: PathBuf::from("/outer/existing_dir"),
                mode: Mode::ReadWrite,
            },
            Mount {
                host: file_src.clone(),
                container: PathBuf::from("/outer/existing_file"),
                mode: Mode::ReadWrite,
            },
        ])
        .unwrap();

        // Missing target inside a real host mount fails without mutating the host.
        assert_err(
            &run(&[
                Mount {
                    host: outer.clone(),
                    container: PathBuf::from("/outer"),
                    mode: Mode::ReadWrite,
                },
                Mount {
                    host: dir_src,
                    container: PathBuf::from("/outer/missing"),
                    mode: Mode::ReadWrite,
                },
            ]),
            "does not exist inside mounted host path",
        );
        assert!(!outer.join("missing").exists());

        // File/directory type mismatch when shadowing fails.
        assert_err(
            &run(&[
                Mount {
                    host: outer,
                    container: PathBuf::from("/outer"),
                    mode: Mode::ReadWrite,
                },
                Mount {
                    host: file_src,
                    container: PathBuf::from("/outer/existing_dir"),
                    mode: Mode::ReadWrite,
                },
            ]),
            "both be directories or both be files",
        );
    }
}
