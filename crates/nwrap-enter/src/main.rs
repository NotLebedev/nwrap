//! Namespace-root entrypoint. Only the launcher selects which directories to
//! hand off; verify their backing mounts here, after Bubblewrap has set them up.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{self, AtFlags, Gid, Mode, OFlags, ResolveFlags, StatxFlags, Uid};
use serde::Deserialize;

const PROFILE: &str = "/run/nwrap/profile";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    setpriv: PathBuf,
    findmnt: PathBuf,
    fixed_env: BTreeMap<String, String>,
}

struct User {
    uid: Uid,
    gid: Gid,
    name: String,
    home: OsString,
}

fn main() -> ExitCode {
    run().unwrap_or_else(|error| {
        eprintln!("nwrap: {error:#}");
        ExitCode::FAILURE
    })
}

fn run() -> Result<ExitCode> {
    let profile = read_profile()?;
    let user = read_user()?;

    // Only the first two separators belong to us; preserve all payload bytes.
    let args: Vec<_> = env::args_os().skip(1).collect();
    let mut groups = args.splitn(3, |arg| arg == "--");
    let homes = groups.next().context("missing home directories")?;
    let overlays = groups.next().context("missing overlay directories")?;
    let payload = groups.next().unwrap_or_default();
    ensure!(!payload.is_empty(), "missing payload");

    hand_off(homes, overlays, &user, &profile.findmnt)?;
    if !activate(&profile.setpriv, &user) {
        return Ok(ExitCode::from(66));
    }

    let error = setpriv(&profile.setpriv, user.uid, user.gid)
        .arg(format!("{PROFILE}/check-nix-and-exec"))
        .args(payload)
        .env_remove("NWRAP_UID")
        .env_remove("NWRAP_GID")
        .env_remove("NWRAP_USER")
        .envs(profile.fixed_env)
        .exec();
    Err(error).context("cannot drop privileges for payload")
}

fn read_profile() -> Result<Profile> {
    let bytes = std::fs::read(format!("{PROFILE}/enter.json")).context("cannot read enter.json")?;
    let profile: Profile = serde_json::from_slice(&bytes).context("invalid enter.json")?;
    if !profile.setpriv.is_absolute() || !profile.findmnt.is_absolute() {
        bail!("enter.json requires absolute tool paths");
    }
    Ok(profile)
}

fn read_user() -> Result<User> {
    let var = |key| env::var(key).with_context(|| format!("missing {key}"));
    let uid = var("NWRAP_UID")?.parse()?;
    let gid = var("NWRAP_GID")?.parse()?;
    if uid == 0 || uid == u32::MAX || gid == u32::MAX {
        bail!("invalid sandbox IDs");
    }
    let name = var("NWRAP_USER")?;
    let home = env::var_os("HOME").context("missing HOME")?;
    if name.is_empty() || home.is_empty() {
        bail!("missing sandbox identity");
    }
    Ok(User {
        uid: Uid::from_raw(uid),
        gid: Gid::from_raw(gid),
        name,
        home,
    })
}

fn hand_off(homes: &[OsString], overlays: &[OsString], user: &User, findmnt: &Path) -> Result<()> {
    let chown = |dir: &OwnedFd, path: &Path| {
        fs::fchown(dir, Some(user.uid), Some(user.gid))
            .with_context(|| format!("cannot chown {}", path.display()))
    };
    for path in homes.iter().map(Path::new) {
        // Absolute lookup starts on the sandbox root tmpfs. Never cross a mount.
        let dir = open_dir(path, ResolveFlags::NO_XDEV)
            .with_context(|| format!("not a private home directory: {}", path.display()))?;
        chown(&dir, path)?;
    }
    for path in overlays.iter().map(Path::new) {
        let dir = open_overlay(path, findmnt)
            .with_context(|| format!("not a private temporary overlay root: {}", path.display()))?;
        chown(&dir, path)?;
        fs::fchmod(dir, Mode::RWXU).with_context(|| format!("cannot chmod {}", path.display()))?;
    }
    Ok(())
}

// Hooks run as capability-free namespace root, not as the payload user.
fn activate(program: &Path, user: &User) -> bool {
    setpriv(program, Uid::ROOT, Gid::ROOT)
        .arg(format!("{PROFILE}/activate"))
        .env_clear()
        .env("PATH", format!("{PROFILE}/bin"))
        .env("HOME", "/root")
        .env("NWRAP_UID", user.uid.to_string())
        .env("NWRAP_GID", user.gid.to_string())
        .env("NWRAP_USER", &user.name)
        .env("NWRAP_HOME", &user.home)
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .status()
        .inspect_err(|error| eprintln!("nwrap: cannot start activation: {error}"))
        .is_ok_and(|status| status.success())
}

fn setpriv(program: &Path, uid: Uid, gid: Gid) -> Command {
    let mut cmd = Command::new(program);
    cmd.arg(format!("--reuid={uid}"))
        .arg(format!("--regid={gid}"))
        .args([
            "--clear-groups",
            "--inh-caps=-all",
            "--ambient-caps=-all",
            "--bounding-set=-all",
            "--no-new-privs",
            "--",
        ]);
    cmd
}

fn open_dir(path: &Path, resolve: ResolveFlags) -> Result<OwnedFd> {
    ensure!(path.is_absolute(), "expected an absolute directory");
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let resolve = resolve | ResolveFlags::NO_SYMLINKS;
    Ok(fs::openat2(fs::CWD, path, flags, Mode::empty(), resolve)?)
}

fn open_overlay(path: &Path, findmnt: &Path) -> Result<OwnedFd> {
    let dir = open_dir(path, ResolveFlags::empty())?;
    let stat = fs::fstat(&dir)?;
    ensure!(stat.st_uid == 0 && stat.st_gid == 0, "not owned by root");
    // A subdirectory has the same mount ID as the root, but not this boundary.
    let parent = fs::statat(&dir, "..", AtFlags::empty())?;
    ensure!(stat.st_dev != parent.st_dev, "not a filesystem boundary");

    let mount = fs::statx(&dir, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    if mount.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        bail!("mount ID unavailable");
    }
    let id = mount.stx_mnt_id;
    for proc_path in ["/proc", "/proc/self/mountinfo"] {
        if fs::statfs(proc_path)?.f_type != fs::PROC_SUPER_MAGIC {
            bail!("{proc_path} is not procfs");
        }
    }

    // Match the pinned mount and its planned location without resolving the
    // target again. Normalize redundant slashes and `.` like the mount planner.
    let output = Command::new(findmnt)
        .env_clear()
        .args(["-krnC", "-o", "FSTYPE,FSROOT,FS-OPTIONS", "--id"])
        .arg(id.to_string())
        .arg("--mountpoint")
        .arg(path.components().collect::<PathBuf>())
        .stderr(Stdio::inherit())
        .output()
        .context("cannot run findmnt")?;
    ensure!(output.status.success(), "mount {id} not found at target");
    if !is_temporary_overlay(&output.stdout) {
        bail!("mount {id} is not a Bubblewrap temporary overlay");
    }
    Ok(dir)
}

fn is_temporary_overlay(row: &[u8]) -> bool {
    let Some(options) = row.trim_ascii_end().strip_prefix(b"overlay / ") else {
        return false;
    };
    !options.contains(&b'\n')
        && options
            .split(|&b| b == b',')
            .any(|opt| opt.starts_with(b"upperdir=/tmp-overlay-upper-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn directory_lookup_rejects_symlinks_and_pins_the_original_inode() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let target = root.join("target");
        std::fs::create_dir_all(target.join("child"))?;
        symlink(&target, root.join("link"))?;
        assert!(open_dir(&root.join("link"), ResolveFlags::empty()).is_err());
        assert!(open_dir(&root.join("link/child"), ResolveFlags::empty()).is_err());

        let dir = open_dir(&target, ResolveFlags::empty())?;
        std::fs::rename(&target, root.join("moved"))?;
        std::fs::create_dir(&target)?;
        let inode = fs::fstat(&dir)?.st_ino;
        assert_ne!(inode, fs::stat(&target)?.st_ino);
        assert_eq!(inode, fs::stat(root.join("moved"))?.st_ino);
        Ok(())
    }

    #[test]
    fn home_lookup_cannot_cross_mounts() {
        assert!(open_dir(Path::new("/proc"), ResolveFlags::NO_XDEV).is_err());
    }

    #[test]
    fn only_a_single_overlay_root_with_a_temporary_upper_is_accepted() {
        assert!(is_temporary_overlay(
            b"overlay / rw,upperdir=/tmp-overlay-upper-1,workdir=/work\n"
        ));
        for row in [
            "ext4 / rw,upperdir=/tmp-overlay-upper-1",
            "overlay /subdir rw,upperdir=/tmp-overlay-upper-1",
            "overlay / rw,upperdir=/other",
            "overlay / rw,lowerdir=/tmp-overlay-upper-1",
            "overlay / rw\noverlay / rw,upperdir=/tmp-overlay-upper-1",
        ] {
            assert!(!is_temporary_overlay(row.as_bytes()), "{row}");
        }
    }
}
