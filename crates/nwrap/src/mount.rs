//! Mount specification parsing, source validation, and destination setup.
//!
//! Supported forms:
//! - `HOST:CONTAINER[:ro|rw|ro+w]`
//! - `CONTAINER[:ro|rw|ro+w]` (mounts the same host path at the same sandbox path)
//!
//! Container paths must be absolute, contain no `..`, and contain no `:`.
//! Host paths in config files must be absolute; CLI host paths may be relative
//! to the current working directory. `~` is never expanded (that is the shell's
//! job).

use std::fs;
use std::os::fd::RawFd;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    ReadWrite,
    ReadOnly,
    TemporaryOverlay,
    OptionalReadOnly,
    OptionalDevice,
}

/// A parsed mount.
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
    let path = Path::new(container);
    if !path.is_absolute() {
        bail!("non-absolute container path in mount spec ({spec})");
    }
    ensure!(
        !path.components().any(|c| c == Component::ParentDir),
        "container path in mount spec ({spec}) may not contain `..`"
    );
    Ok(path.to_path_buf())
}

pub fn parse_spec(spec: &str, relative_base: Option<&Path>) -> Result<Mount> {
    let spec = spec.trim();
    ensure!(!spec.is_empty(), "empty mount spec");
    let parts: Vec<_> = spec.split(':').collect();
    let (body, mode) = match parts.split_last() {
        Some((&"ro", body)) => (body, Mode::ReadOnly),
        Some((&"rw", body)) => (body, Mode::ReadWrite),
        Some((&"ro+w", body)) => (body, Mode::TemporaryOverlay),
        _ => (parts.as_slice(), Mode::ReadWrite),
    };
    let (host, container) = match body {
        [] => bail!("mount spec ({spec}) has a mode but no path"),
        [container] => {
            let container = parse_container_path(container, spec)?;
            (container.clone(), container)
        }
        [host, container] => {
            ensure!(!host.is_empty(), "empty host path in mount spec ({spec})");
            let host = resolve_host(host, spec, relative_base)?;
            (host, parse_container_path(container, spec)?)
        }
        _ => bail!(
            "mount spec ({spec}) has too many ':' separators; container paths may not contain ':'"
        ),
    };
    Ok(Mount {
        host,
        container,
        mode,
    })
}

pub const NIX_DAEMON_DIR: &str = "/nix/var/nix/daemon-socket";
pub const PROFILE: &str = "/run/nwrap/profile";
pub const HELPER_PATH: &str = "/run/nwrap/helper";
pub const SHIM_DIR: &str = "/run/nwrap/bin";
const SHIM_PATH: &str = "/run/nwrap/shim";

pub struct Layout {
    pub sandbox_base: PathBuf,
    pub home: PathBuf,
    pub workspace: PathBuf,
    pub workspace_target: PathBuf,
}

/// Keep the original path only for workspaces strictly below home.
pub fn workspace_target(workspace: &Path, home: &Path) -> PathBuf {
    if workspace != home && workspace.starts_with(home) {
        workspace.to_path_buf()
    } else {
        PathBuf::from("/workspace")
    }
}

pub struct Directory {
    pub target: PathBuf,
    pub permissions: u16,
}

impl Directory {
    fn new(target: impl Into<PathBuf>, permissions: u16) -> Self {
        Self {
            target: target.into(),
            permissions,
        }
    }
}

pub enum Step {
    Tmpfs(Directory),
    Proc,
    Dev,
    Dir(Directory),
    Bind(Mount),
    Data {
        fd: RawFd,
        target: &'static Path,
    },
    Symlink {
        link_to: &'static Path,
        link_path: &'static Path,
    },
}

impl Step {
    fn target(&self) -> &Path {
        match self {
            Self::Bind(mount) => &mount.container,
            Self::Dir(dir) | Self::Tmpfs(dir) => &dir.target,
            Self::Data { target, .. } => target,
            Self::Symlink { link_path, .. } => link_path,
            Self::Proc => Path::new("/proc"),
            Self::Dev => Path::new("/dev"),
        }
    }
}

#[derive(Default)]
pub struct Plan {
    steps: Vec<Step>,
}

impl Plan {
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// Transfer only directories we created on the root tmpfs under HOME.
    /// A later bind over a directory or its parent hides it.
    pub fn home_dirs<'a>(&'a self, home: &'a Path) -> impl Iterator<Item = &'a Path> {
        self.steps.iter().enumerate().filter_map(move |(i, step)| {
            let target = match step {
                Step::Dir(dir) if dir.target.starts_with(home) => &dir.target,
                _ => return None,
            };
            (!self.covered_by_later_bind(i, target)).then_some(target.as_path())
        })
    }

    /// Transfer only temporary overlay roots that will be visible at entry.
    pub fn overlay_dirs(&self) -> impl Iterator<Item = &Path> {
        self.steps
            .iter()
            .enumerate()
            .filter_map(|(i, step)| match step {
                Step::Bind(Mount {
                    container,
                    mode: Mode::TemporaryOverlay,
                    ..
                }) if !self.covered_by_later_bind(i, container) => Some(container.as_path()),
                _ => None,
            })
    }

    fn covered_by_later_bind(&self, i: usize, target: &Path) -> bool {
        self.steps[i + 1..]
            .iter()
            .any(|step| matches!(step, Step::Bind(mount) if target.starts_with(&mount.container)))
    }

    #[cfg(test)]
    pub(crate) fn from_steps(steps: Vec<Step>) -> Self {
        Self { steps }
    }

    fn has_target(&self, target: &Path) -> bool {
        self.steps.iter().any(|step| step.target() == target)
    }

    fn dir(&mut self, target: impl AsRef<Path>, permissions: u16) {
        let target = target.as_ref();
        if !self.has_target(target) {
            let dir = Directory::new(target, permissions);
            self.steps.push(Step::Dir(dir));
        }
    }

    fn dirs(&mut self, paths: impl IntoIterator<Item = impl AsRef<Path>>) {
        for path in paths {
            self.dir(path, 0o755);
        }
    }

    fn ancestors(&mut self, path: &Path) {
        let parents: Vec<_> = path
            .ancestors()
            .skip(1)
            .take_while(|p| *p != Path::new("/"))
            .collect();
        self.dirs(parents.into_iter().rev());
    }

    fn bind(&mut self, mount: Mount) -> Result<()> {
        // Decide whether an optional bind is present before validating any
        // later destinations that might depend on it.
        let source = match fs::metadata(&mount.host) {
            Err(error)
                if matches!(mount.mode, Mode::OptionalReadOnly | Mode::OptionalDevice)
                    && error.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(());
            }
            result => result.with_context(|| {
                format!("mount source is not accessible: {}", mount.host.display())
            })?,
        };
        if mount.mode == Mode::TemporaryOverlay {
            use rustix::fs::{Access, AtFlags, Mode, OFlags, accessat, open};

            ensure!(
                source.is_dir(),
                "mount source for :ro+w must be a directory: {}",
                mount.host.display()
            );
            open(
                &mount.host,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .and_then(|fd| accessat(&fd, ".", Access::EXEC_OK, AtFlags::EACCESS))
            .with_context(|| {
                format!(
                    "lower directory must be readable and searchable: {}",
                    mount.host.display()
                )
            })?;
        }
        // A later bind can hide an earlier one, even if the earlier one is deeper.
        let parent = self.steps.iter().rev().find(|step| {
            !matches!(step, Step::Dir(_)) && mount.container.starts_with(step.target())
        });
        match parent {
            Some(Step::Bind(base)) => check_nested_target(&mount, base, source.is_dir())?,
            Some(Step::Symlink { .. } | Step::Data { .. }) => bail!(
                "mount destination {} overlaps a sandbox setup file",
                mount.container.display()
            ),
            _ => {
                ensure!(
                    source.is_dir() || !self.has_target(&mount.container),
                    "mount destination {} is already a directory",
                    mount.container.display()
                );
                self.ancestors(&mount.container);
            }
        }
        self.steps.push(Step::Bind(mount));
        Ok(())
    }
}

fn validate_targets(mounts: &[Mount], layout: &Layout, containers: bool) -> Result<()> {
    let always_reserved = [PROFILE, "/nix/store", NIX_DAEMON_DIR];
    let container_reserved = ["/etc/subuid", "/etc/subgid", "/proc", "/run/nwrap"];
    for target in [&layout.home, &layout.workspace_target]
        .into_iter()
        .chain(mounts.iter().map(|mount| &mount.container))
    {
        ensure!(
            !target.components().any(|part| part == Component::ParentDir),
            "container mount destination {} may not contain `..`",
            target.display()
        );
        for reserved in always_reserved
            .into_iter()
            .chain(container_reserved.into_iter().filter(|_| containers))
            .map(Path::new)
        {
            ensure!(
                !target.starts_with(reserved) && !reserved.starts_with(target),
                "container mount destination {} overlaps reserved path {}",
                target.display(),
                reserved.display()
            );
        }
    }
    Ok(())
}

pub fn plan(mounts: &[Mount], layout: &Layout, containers: bool) -> Result<Plan> {
    validate_targets(mounts, layout, containers)?;

    let mut plan = Plan {
        steps: vec![
            Step::Tmpfs(Directory::new("/", 0o755)),
            Step::Proc,
            Step::Dev,
        ],
    };
    plan.dir("/tmp", 0o1777);
    plan.dirs(["/bin", "/usr", "/usr/bin", "/etc", "/run", "/run/nwrap"]);
    plan.dirs(["/nix", "/nix/var", "/nix/var/nix"]);
    if containers {
        plan.dir("/dev/net", 0o755);
        plan.steps
            .push(Step::Tmpfs(Directory::new("/dev/shm", 0o1777)));
        plan.dirs([SHIM_DIR, "/sys", "/sys/fs", "/var"]);
        plan.dir("/var/tmp", 0o1777);
    }

    for path in ["/nix/store", NIX_DAEMON_DIR] {
        plan.bind(bind(path, path, Mode::ReadOnly))?;
    }
    plan.bind(bind(&layout.sandbox_base, PROFILE, Mode::ReadOnly))?;
    if containers {
        for (fd, target) in [(3, HELPER_PATH), (4, SHIM_PATH)] {
            plan.steps.push(Step::Data {
                fd,
                target: Path::new(target),
            });
        }
        for (path, mode) in [
            ("/sys/fs/cgroup", Mode::OptionalReadOnly),
            ("/dev/net/tun", Mode::OptionalDevice),
        ] {
            plan.bind(bind(path, path, mode))?;
        }
    }
    for (link_to, link_path) in [
        ("/run/nwrap/profile/bin/sh", "/bin/sh"),
        ("/run/nwrap/profile/bin/env", "/usr/bin/env"),
    ] {
        plan.steps.push(Step::Symlink {
            link_to: Path::new(link_to),
            link_path: Path::new(link_path),
        });
    }
    for path in ["/etc/hosts", "/etc/resolv.conf"] {
        plan.bind(bind(path, path, Mode::OptionalReadOnly))?;
    }

    // Skip the root tmpfs itself: HOME must live on it, not on another mount.
    let overlaps_home = plan.steps.iter().skip(1).any(|step| {
        step.target().starts_with(&layout.home)
            || !matches!(step, Step::Dir(_)) && layout.home.starts_with(step.target())
    });
    ensure!(
        !overlaps_home,
        "HOME {} overlaps the sandbox's system directories",
        layout.home.display()
    );
    plan.ancestors(&layout.home);
    plan.dir(&layout.home, 0o700);
    plan.bind(bind(
        &layout.workspace,
        &layout.workspace_target,
        Mode::ReadWrite,
    ))?;
    for mount in mounts {
        plan.bind(mount.clone())?;
    }
    Ok(plan)
}

fn bind(host: impl Into<PathBuf>, container: impl Into<PathBuf>, mode: Mode) -> Mount {
    Mount {
        host: host.into(),
        container: container.into(),
        mode,
    }
}

fn check_nested_target(mount: &Mount, base: &Mount, is_dir: bool) -> Result<()> {
    let relative = mount.container.strip_prefix(&base.container)?;
    let mut path = base.host.clone();
    let missing = || {
        format!(
            "mount destination {} does not exist inside mounted host path {}",
            mount.container.display(),
            base.container.display()
        )
    };
    let mut meta = fs::metadata(&path).with_context(missing)?;
    for part in relative {
        path.push(part);
        meta = fs::symlink_metadata(&path).with_context(missing)?;
        // A symlink can resolve differently inside the sandbox than on the host.
        ensure!(
            !meta.is_symlink(),
            "mount destination {} crosses a symlink inside mounted host path {}",
            mount.container.display(),
            base.container.display()
        );
    }
    if base.mode == Mode::TemporaryOverlay && !relative.as_os_str().is_empty() {
        use rustix::fs::{Mode, OFlags, ResolveFlags, open, openat2};

        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let root = open(&base.host, flags | OFlags::DIRECTORY, Mode::empty())?;
        // OverlayFS does not include mounts below the lower directory.
        openat2(
            &root,
            relative,
            flags,
            Mode::empty(),
            ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
        )
        .with_context(|| {
            format!(
                "cannot validate mount destination {} without crossing a submount or symlink in overlay source {}",
                mount.container.display(),
                base.host.display()
            )
        })?;
    }
    ensure!(
        meta.is_dir() == is_dir,
        "mount source {} and destination {} must both be directories or both be files",
        mount.host.display(),
        mount.container.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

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
            parse_spec("/data:/view:ro+w", None).unwrap(),
            bind("/data", "/view", Mode::TemporaryOverlay)
        );
        assert_eq!(
            parse_spec("/tmpvol:ro+w", None).unwrap(),
            bind("/tmpvol", "/tmpvol", Mode::TemporaryOverlay)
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
            ("ro+w", None, "mode but no path"),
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
    fn workspace_path_is_preserved_only_below_home() {
        let home = Path::new("/home/u");
        let inside = Path::new("/home/u/project");
        assert_eq!(workspace_target(inside, home), inside);
        for path in ["/home/u", "/srv/project", "/home/user/project"] {
            assert_eq!(
                workspace_target(Path::new(path), home),
                Path::new("/workspace")
            );
        }
    }

    #[test]
    fn mounts_cannot_cover_reserved_paths() {
        let layout = Layout {
            sandbox_base: PathBuf::from("/base"),
            home: PathBuf::from("/home/u"),
            workspace: PathBuf::from("/work"),
            workspace_target: PathBuf::from("/workspace"),
        };
        for (target, base_allowed, containers_allowed) in [
            ("/nix", false, false),
            ("/nix/store/dependency", false, false),
            ("/nix/var/nix/daemon-socket/socket", false, false),
            ("/run", false, false),
            ("/run/nwrap/profile/check-nix-and-exec", false, false),
            ("/etc/containers", true, true),
            ("/etc", true, false),
            ("/etc/subuid", true, false),
            ("/proc", true, false),
            ("/run/nwrap/bin", true, false),
        ] {
            let mounts = [bind("/source", target, Mode::ReadWrite)];
            assert_eq!(
                validate_targets(&mounts, &layout, false).is_ok(),
                base_allowed
            );
            assert_eq!(
                validate_targets(&mounts, &layout, true).is_ok(),
                containers_allowed
            );
        }
    }

    #[test]
    fn nested_bind_checks_the_visible_host_tree() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("parent");
        let child = root.path().join("child");
        let replacement = root.path().join("replacement");
        for path in [
            parent.join("nested"),
            child.join("target"),
            replacement.join("nested"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        let file = root.path().join("file");
        fs::write(&file, "content").unwrap();
        std::os::unix::fs::symlink("target", child.join("alias")).unwrap();

        let mut plan = Plan::default();
        assert_err(
            &plan.bind(bind(&file, "/overlay", Mode::TemporaryOverlay)),
            "mount source for :ro+w must be a directory",
        );
        plan.bind(bind(parent, "/outer", Mode::TemporaryOverlay))
            .unwrap();
        plan.bind(bind(&child, "/outer/nested", Mode::ReadWrite))
            .unwrap();
        plan.bind(bind(&child, "/outer/nested/target", Mode::ReadOnly))
            .unwrap();
        assert_err(
            &plan.bind(bind(&file, "/outer/nested/target", Mode::ReadWrite)),
            "both be directories or both be files",
        );
        assert_err(
            &plan.bind(bind(&child, "/outer/nested/alias", Mode::ReadWrite)),
            "crosses a symlink",
        );
        assert_err(
            &plan.bind(bind(
                root.path().join("missing"),
                "/unused",
                Mode::ReadWrite,
            )),
            "mount source is not accessible",
        );

        // The last outer bind hides both nested binds; their targets must not
        // be used to validate the next destination.
        plan.bind(bind(&replacement, "/outer", Mode::ReadWrite))
            .unwrap();
        assert_err(
            &plan.bind(bind(&child, "/outer/nested/target", Mode::ReadWrite)),
            "does not exist inside mounted host path",
        );
        assert!(!replacement.join("nested/target").exists());
    }

    #[test]
    fn overlay_dirs_include_only_visible_roots() {
        let plan = Plan::from_steps(
            [
                ("/open", Mode::TemporaryOverlay),
                ("/replaced", Mode::TemporaryOverlay),
                ("/replaced/./", Mode::ReadOnly),
                ("/parent/hidden", Mode::TemporaryOverlay),
                ("/parent", Mode::ReadWrite),
                ("/with-child", Mode::TemporaryOverlay),
                ("/with-child/child", Mode::ReadOnly),
            ]
            .into_iter()
            .map(|(target, mode)| Step::Bind(bind("/source", target, mode)))
            .collect(),
        );
        assert_eq!(
            plan.overlay_dirs().collect::<Vec<_>>(),
            [Path::new("/open"), Path::new("/with-child")]
        );
    }

    #[test]
    fn missing_optional_bind_does_not_cover_later_targets() {
        let root = tempfile::tempdir().unwrap();
        let mut plan = Plan::default();
        plan.bind(bind(
            root.path().join("missing"),
            "/outer",
            Mode::OptionalReadOnly,
        ))
        .unwrap();
        plan.bind(bind(root.path(), "/outer/child", Mode::ReadWrite))
            .unwrap();
        assert_eq!(
            plan.home_dirs(Path::new("/outer")).collect::<Vec<_>>(),
            [Path::new("/outer")]
        );
    }

    #[test]
    fn home_dirs_exclude_covered_paths_and_host_targets() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("inside")).unwrap();
        let mut plan = Plan::default();
        let home = Path::new("/home/u");
        plan.dir(home, 0o700);
        plan.bind(bind(
            root.path(),
            home.join("shadowed/inside"),
            Mode::ReadOnly,
        ))
        .unwrap();
        plan.bind(bind(root.path(), home.join("shadowed"), Mode::ReadOnly))
            .unwrap();
        plan.bind(bind(root.path(), home.join("kept/inside"), Mode::ReadOnly))
            .unwrap();
        assert_eq!(
            plan.home_dirs(home).collect::<Vec<_>>(),
            [home, Path::new("/home/u/kept")]
        );
    }
}
