//! Privileged side of nested user-namespace support.
//!
//! `nwrap-helper` has two internal modes:
//! - `--entry`: runs as outer namespace root, starts the broker, then execs the
//!   sandbox profile entry;
//! - `--broker`: listens on the sandbox Unix socket, translates host subordinate
//!   IDs into parent-namespace IDs, and writes `/proc/<pid>/{uid,gid}_map`.
//!
//! The broker only runs inside the sandbox's outer user namespace (mapped to
//! the invoking user's host subordinate UID), never in the host namespace.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use super::ids::{SUBGID, SUBUID, write_guest_ids};
use super::protocol::{
    EXCHANGE_TIMEOUT, IdKind, IdRange, MAX_MAP_BYTES, MAX_MAP_LINES, MAX_REQUEST_BYTES,
    MAX_RESPONSE_BYTES, MapRequest, parse_request, read_frame, write_frame,
};
use super::{HELPER_BROKER_FLAG, HELPER_ENTRY_FLAG, HELPER_PATH, SHIM_DIR, SHIM_PATH, SOCKET_PATH};
use crate::bwrap::PROFILE_ENTRY;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct ParentMaps {
    uid: Vec<IdRange>,
    gid: Vec<IdRange>,
}

impl ParentMaps {
    fn read() -> Result<Self> {
        Ok(Self {
            uid: read_delegatable_map("/proc/self/uid_map")?,
            gid: read_delegatable_map("/proc/self/gid_map")?,
        })
    }
}

pub fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let _program = args.next();
    match args.next().as_deref() {
        Some(value) if value == HELPER_ENTRY_FLAG => run_entry(args),
        Some(value) if value == HELPER_BROKER_FLAG => {
            if args.next().is_some() {
                eprintln!("nwrap-helper: `{HELPER_BROKER_FLAG}` takes no arguments");
                return ExitCode::FAILURE;
            }
            run_broker()
        }
        _ => {
            eprintln!("nwrap-helper: expected `{HELPER_ENTRY_FLAG}` or `{HELPER_BROKER_FLAG}`");
            ExitCode::from(1)
        }
    }
}

fn run_entry(args: impl Iterator<Item = OsString>) -> ExitCode {
    let mut broker = match setup_helper() {
        Ok(broker) => broker,
        Err(error) => {
            eprintln!("nwrap: cannot enable nested user namespace support: {error:#}");
            return ExitCode::FAILURE;
        }
    };

    let error = Command::new(PROFILE_ENTRY).args(args).exec();
    stop_broker(&mut broker);
    eprintln!("error: cannot execute sandbox entry: {error}");
    ExitCode::FAILURE
}

fn prepare_guest_ids() -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    let etc = fs::symlink_metadata("/etc").context("cannot check /etc")?;
    let root = fs::metadata("/").context("cannot check sandbox root")?;
    if !etc.is_dir() || etc.dev() != root.dev() {
        bail!("/etc must be a directory on the sandbox root tmpfs");
    }
    let name = std::env::var("NWRAP_USER").context("missing NWRAP_USER")?;
    let uid = std::env::var("NWRAP_UID")?
        .parse()
        .context("invalid NWRAP_UID")?;
    let gid = std::env::var("NWRAP_GID")?
        .parse()
        .context("invalid NWRAP_GID")?;
    let maps = ParentMaps::read()?;
    write_guest_ids(SUBUID, &name, &maps.uid, uid)?;
    write_guest_ids(SUBGID, &name, &maps.gid, gid)
}

fn setup_helper() -> Result<Child> {
    prepare_guest_ids().context("cannot prepare guest subordinate IDs")?;
    for name in ["newuidmap", "newgidmap"] {
        let link = Path::new(SHIM_DIR).join(name);
        symlink(SHIM_PATH, &link)
            .with_context(|| format!("cannot create helper shim {}", link.display()))?;
    }

    start_broker(Command::new(HELPER_PATH).arg(HELPER_BROKER_FLAG))
}

fn start_broker(command: &mut Command) -> Result<Child> {
    // Only the entry helper and broker hold these endpoints. A connection to
    // the public socket does not prove that setup and permissions are ready.
    let (parent, child) = UnixStream::pair().context("cannot create broker readiness channel")?;
    let mut child = command
        // The broker should not receive job-control signals sent to the payload.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(child)))
        .spawn()
        .context("cannot start nested user namespace broker")?;
    // Drop the parent's copy held by Command, so an early child exit gives EOF.
    command.stdout(Stdio::null());

    let ready = read_frame(&parent, 2, Instant::now() + STARTUP_TIMEOUT).and_then(|line| {
        if line != "OK" {
            bail!("unexpected broker readiness message");
        }
        Ok(())
    });
    if let Err(error) = ready {
        stop_broker(&mut child);
        return Err(error).context("mapping broker did not become ready");
    }
    Ok(child)
}

fn stop_broker(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn run_broker() -> ExitCode {
    match broker() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("nwrap-helper: {error:#}");
            ExitCode::from(1)
        }
    }
}

fn broker() -> Result<()> {
    let maps = ParentMaps::read()?;

    let listener =
        UnixListener::bind(SOCKET_PATH).with_context(|| format!("cannot bind {SOCKET_PATH}"))?;
    fs::set_permissions(SOCKET_PATH, fs::Permissions::from_mode(0o666))
        .with_context(|| format!("cannot set permissions on {SOCKET_PATH}"))?;
    {
        let mut ready = io::stdout().lock();
        ready
            .write_all(b"OK\n")
            .context("cannot signal broker readiness")?;
        ready.flush().context("cannot flush broker readiness")?;
    }

    loop {
        match listener.accept() {
            Ok((stream, _address)) => {
                let _ = handle_connection(&stream, &maps);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("nested namespace broker listener failed"),
        }
    }
}

fn handle_connection(stream: &UnixStream, maps: &ParentMaps) -> Result<()> {
    let deadline = Instant::now() + EXCHANGE_TIMEOUT;
    let response = match read_frame(stream, MAX_REQUEST_BYTES, deadline)
        .and_then(|request| process_request(&request, maps))
    {
        Ok(()) => "OK\n".to_owned(),
        Err(error) => {
            let message = format!("ERR {error:#}").replace(['\n', '\r'], " ");
            if message.len() <= MAX_RESPONSE_BYTES {
                format!("{message}\n")
            } else {
                "ERR mapping failed\n".to_owned()
            }
        }
    };
    write_frame(stream, response.as_bytes(), deadline).context("cannot write broker response")
}

fn process_request(request: &str, maps: &ParentMaps) -> Result<()> {
    let MapRequest { kind, pid, ranges } = parse_request(request)?;
    let own = match kind {
        IdKind::Uid => &maps.uid,
        IdKind::Gid => &maps.gid,
    };

    let mut translated = Vec::new();
    for range in &ranges {
        let mut parts = translate_id_range(own, range).with_context(|| {
            format!(
                "cannot map {} range ({} {} {})",
                kind.word(),
                range.inner,
                range.outer,
                range.count
            )
        })?;
        if translated.len() + parts.len() > MAX_MAP_LINES {
            bail!("translated mapping exceeds {MAX_MAP_LINES} lines");
        }
        translated.append(&mut parts);
    }
    translated.sort_by_key(|line| line.inner);

    let mut content = String::new();
    for line in &translated {
        writeln!(&mut content, "{} {} {}", line.inner, line.outer, line.count)
            .map_err(|_| anyhow!("cannot format ID map"))?;
    }
    if content.len() > MAX_MAP_BYTES {
        bail!("translated mapping exceeds {MAX_MAP_BYTES} bytes");
    }

    let path = format!("/proc/{pid}/{}_map", kind.word());
    fs::write(&path, content).with_context(|| format!("cannot write {path}"))
}

fn translate_id_range(own: &[IdRange], requested: &IdRange) -> Result<Vec<IdRange>> {
    // Linux reserves u32::MAX as an ID, but it can be an exclusive end.
    requested
        .inner
        .checked_add(requested.count)
        .context("inner ID range overflows")?;
    let requested_end = requested
        .outer
        .checked_add(requested.count)
        .context("outer ID range overflows")?;

    let mut translated = Vec::new();
    let mut covered = 0;
    // Parent ranges come from the kernel: their ends fit and they don't overlap.
    for line in own {
        let overlap_start = requested.outer.max(line.outer);
        let overlap_end = requested_end.min(line.outer + line.count);
        if overlap_start >= overlap_end {
            continue;
        }

        let count = overlap_end - overlap_start;
        translated.push(IdRange {
            inner: requested.inner + (overlap_start - requested.outer),
            outer: line.inner + (overlap_start - line.outer),
            count,
        });
        covered += count;
    }

    if covered != requested.count {
        bail!(
            "outer IDs {}..{requested_end} are not all mapped in the parent user namespace",
            requested.outer
        );
    }
    Ok(translated)
}

fn read_delegatable_map(path: &str) -> Result<Vec<IdRange>> {
    let text = fs::read_to_string(path).with_context(|| format!("cannot read {path}"))?;
    let mut map = parse_id_map(&text).with_context(|| format!("invalid ID map in {path}"))?;
    reserve_setup_id(&mut map);
    Ok(map)
}

/// Outer namespace zero owns the helper's files. Keep it out of both the
/// guest subid files and the ranges that the broker accepts.
fn reserve_setup_id(map: &mut Vec<IdRange>) {
    map.retain_mut(|range| {
        if range.inner != 0 {
            return true;
        }
        if range.count == 1 {
            return false;
        }
        range.inner = 1;
        range.outer += 1;
        range.count -= 1;
        true
    });
}

fn parse_id_map(text: &str) -> Result<Vec<IdRange>> {
    let mut ranges = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(inner) = fields.next() else {
            continue;
        };
        let outer = fields
            .next()
            .ok_or_else(|| anyhow!("ID map line is missing OUTER ID"))?;
        let count = fields
            .next()
            .ok_or_else(|| anyhow!("ID map line is missing COUNT"))?;
        if fields.next().is_some() {
            bail!("ID map line has extra fields");
        }
        let range = IdRange {
            inner: inner
                .parse()
                .with_context(|| format!("invalid inner ID `{inner}`"))?,
            outer: outer
                .parse()
                .with_context(|| format!("invalid outer ID `{outer}`"))?,
            count: count
                .parse()
                .with_context(|| format!("invalid count `{count}`"))?,
        };
        if range.count == 0 {
            bail!("ID map line has zero COUNT");
        }
        ranges.push(range);
    }
    if ranges.is_empty() {
        bail!("ID map is empty");
    }
    Ok(ranges)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::containers::protocol::format_request;

    const UID_MAP: &str = "\
         1000       1000          1
            0     100000       1000
         1001     101000      64536
";
    const GID_MAP: &str = "\
          100        100          1
            0     100000        100
          101     100100      65436
";

    fn range(inner: u32, outer: u32, count: u32) -> IdRange {
        IdRange {
            inner,
            outer,
            count,
        }
    }

    #[test]
    fn broker_that_exits_before_readiness_is_a_startup_error() {
        let exe = std::env::current_exe().unwrap();
        let result = start_broker(
            Command::new(exe)
                .arg("--nwrap-test-early-exit")
                .stderr(Stdio::null()),
        );
        assert_err(&result, "mapping broker did not become ready");
        assert_err(&result, "connection closed");
    }

    #[test]
    fn parses_parent_id_maps() {
        assert_eq!(
            parse_id_map(UID_MAP).expect("parse uid map"),
            vec![
                range(1000, 1000, 1),
                range(0, 100_000, 1000),
                range(1001, 101_000, 64536),
            ]
        );
        assert_eq!(
            parse_id_map(GID_MAP).expect("parse gid map"),
            vec![
                range(100, 100, 1),
                range(0, 100_000, 100),
                range(101, 100_100, 65436),
            ]
        );
        assert!(parse_id_map("").is_err());
        assert!(parse_id_map("1 2\n").is_err());
        assert!(parse_id_map("1 2 3 4\n").is_err());
        assert!(parse_id_map("1 2 0\n").is_err());
    }

    #[test]
    fn reserves_setup_id_without_touching_the_self_map() {
        let mut map = parse_id_map(UID_MAP).unwrap();
        reserve_setup_id(&mut map);
        assert_eq!(
            map,
            vec![
                range(1000, 1000, 1),
                range(1, 100_001, 999),
                range(1001, 101_000, 64536)
            ]
        );
        assert_err(
            &translate_id_range(&map, &range(1, 100_000, 2)),
            "not all mapped",
        );

        let mut map = vec![range(0, 100_000, 1), range(1000, 1000, 1)];
        reserve_setup_id(&mut map);
        assert_eq!(map, vec![range(1000, 1000, 1)]);
    }

    #[test]
    fn translates_podman_mappings_to_parent_ids() {
        let own = parse_id_map(UID_MAP).expect("parse uid map");
        let root = translate_id_range(&own, &range(0, 1000, 1)).expect("translate root uid");
        assert_eq!(root, vec![range(0, 1000, 1)]);

        let uid_segments =
            translate_id_range(&own, &range(1, 100_000, 65536)).expect("translate subuids");
        assert_eq!(
            uid_segments,
            vec![range(1, 0, 1000), range(1001, 1001, 64536)]
        );

        let own_gid = parse_id_map(GID_MAP).expect("parse gid map");
        let root_gid = translate_id_range(&own_gid, &range(0, 100, 1)).expect("translate root gid");
        assert_eq!(root_gid, vec![range(0, 100, 1)]);
        let gid_segments =
            translate_id_range(&own_gid, &range(1, 100_000, 65536)).expect("translate subgids");
        assert_eq!(gid_segments, vec![range(1, 0, 100), range(101, 101, 65436)]);
    }

    #[test]
    fn translates_through_the_highest_valid_id() {
        let last = u32::MAX - 1;
        let own = [range(last - 1, last - 1, 2)];
        let translated = translate_id_range(&own, &range(last, last, 1)).unwrap();
        assert_eq!(translated, vec![range(last, last, 1)]);
    }

    #[test]
    fn rejects_ranges_containing_the_reserved_id() {
        let last = u32::MAX - 1;
        let own = [range(last - 1, last - 1, 2)];
        assert_err(
            &translate_id_range(&own, &range(last, last - 1, 2)),
            "inner ID range overflows",
        );
        assert_err(
            &translate_id_range(&own, &range(last - 1, last, 2)),
            "outer ID range overflows",
        );
    }

    #[test]
    fn rejects_unmapped_outer_ranges() {
        let own = parse_id_map(UID_MAP).expect("parse uid map");
        assert_err(
            &translate_id_range(&own, &range(0, 1000, 2)),
            "not all mapped",
        );
        assert_err(
            &translate_id_range(&own, &range(0, 99_999, 2)),
            "not all mapped",
        );
    }

    #[test]
    fn parses_and_formats_requests() {
        let request = MapRequest {
            kind: IdKind::Uid,
            pid: 123,
            ranges: vec![range(0, 1000, 1), range(1, 100_000, 65536)],
        };
        let line = format_request(&request).expect("format request");
        assert_eq!(
            line,
            "{\"kind\":\"uid\",\"pid\":123,\"ranges\":[{\"inner\":0,\"outer\":1000,\"count\":1},{\"inner\":1,\"outer\":100000,\"count\":65536}]}\n"
        );

        let parsed = parse_request(&line).expect("parse request");
        assert_eq!(parsed, request);
    }

    fn assert_err<T: std::fmt::Debug>(result: &Result<T>, needle: &str) {
        assert!(
            result
                .as_ref()
                .is_err_and(|error| format!("{error:#}").contains(needle)),
            "expected error containing {needle:?}, got {result:?}"
        );
    }
}
