//! Launch-time write-target and capacity preflight for runner processes.
//!
//! Relay launches CLIs that persist sessions, background output, artifacts and
//! scratch under their own identity. A worktree with free space does not prove
//! the session tree, background-output directory or scratch directory is on the
//! same mount or has usable blocks/inodes. Resolve every launch target under
//! the actual process identity, check unprivileged available blocks and inodes
//! on that target's own mount, then run a bounded exclusive write/read-back
//! probe before spawning the CLI. Failures stop launch, report the target path,
//! failure kind, mount and capacity without touching other files.

use std::env;
use std::ffi::{CString, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::raw::{c_char, c_int, c_ulong};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Startup admission headroom floor for blocks in bytes. This floor covers a
/// bounded rollout/session write plus the probe itself; it is an admission
/// floor, not a live reservation or a guarantee for the rest of the turn.
pub const MIN_FREE_BYTES: u64 = 512 * 1024 * 1024;
/// Startup admission headroom floor for free inodes. Worktree checkouts and
/// session/output files also consume inodes, so a mount with free blocks can
/// still be unusable when its inode table is exhausted.
pub const MIN_FREE_INODES: u64 = 65_536;
/// Identifies the fixed threshold policy recorded in every failure receipt.
pub const THRESHOLD_SOURCE: &str = "relay-launch-headroom-v1";

/// Bounded probe payload: one small exclusive file per target, written once,
/// synced, and read back byte-for-byte before removing only that probe file.
const PROBE_PAYLOAD: &[u8] = b"relay write preflight probe\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub min_free_bytes: u64,
    pub min_free_inodes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            min_free_bytes: MIN_FREE_BYTES,
            min_free_inodes: MIN_FREE_INODES,
        }
    }
}

impl Limits {
    pub fn source_text(&self) -> String {
        format!(
            "min_free_bytes={} min_free_inodes={} source={}",
            self.min_free_bytes, self.min_free_inodes, THRESHOLD_SOURCE
        )
    }
}

#[derive(Debug, Clone)]
pub struct LaunchEnv {
    pub home: Option<PathBuf>,
    pub temp_dir: PathBuf,
    pub cwd: PathBuf,
}

impl LaunchEnv {
    /// Snapshot the environment the runner process will inherit. Missing HOME
    /// is preserved as `None` so runner-specific home targets fail resolution
    /// instead of silently falling back to an unrelated directory.
    pub fn from_process() -> io::Result<Self> {
        let cwd = env::current_dir()?;
        let home = env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let temp_dir = ["TMPDIR", "TMP", "TEMP"]
            .iter()
            .find_map(|key| {
                env::var_os(key)
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        Ok(Self {
            home,
            temp_dir,
            cwd,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTarget {
    pub label: &'static str,
    pub path: PathBuf,
    pub missing_env: Option<&'static str>,
}

impl WriteTarget {
    pub fn new(label: &'static str, path: PathBuf) -> Self {
        Self {
            label,
            path,
            missing_env: None,
        }
    }

    fn missing(label: &'static str, var: &'static str) -> Self {
        Self {
            label,
            path: PathBuf::new(),
            missing_env: Some(var),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReceipt {
    pub label: &'static str,
    pub path: PathBuf,
    pub mount: String,
    pub available_bytes: u64,
    pub available_inodes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Environment,
    Resolution,
    CapacityRead,
    LowBlocks,
    LowInodes,
    PrepareDir,
    WriteOpen,
    Write,
    ShortWrite,
    Sync,
    ReadBack,
    Cleanup,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Resolution => "resolution",
            Self::CapacityRead => "capacity-read",
            Self::LowBlocks => "low-blocks",
            Self::LowInodes => "low-inodes",
            Self::PrepareDir => "prepare-dir",
            Self::WriteOpen => "write-open",
            Self::Write => "write",
            Self::ShortWrite => "short-write",
            Self::Sync => "sync",
            Self::ReadBack => "read-back",
            Self::Cleanup => "cleanup",
        }
    }
}

#[derive(Debug)]
pub struct ProbeError {
    pub kind: FailureKind,
    pub error: io::Error,
}

impl ProbeError {
    pub fn io(kind: FailureKind, error: io::Error) -> Self {
        Self { kind, error }
    }

    pub fn msg(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            error: io::Error::other(message.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreflightFailure {
    pub target: WriteTarget,
    pub resolved_path: PathBuf,
    pub kind: FailureKind,
    pub error: String,
    pub identity: String,
    pub mount: String,
    pub capacity_blocks: String,
    pub capacity_inodes: String,
    pub limits: Limits,
}

impl PreflightFailure {
    fn without_space(
        target: WriteTarget,
        resolved_path: PathBuf,
        kind: FailureKind,
        error: String,
        limits: Limits,
    ) -> Self {
        Self {
            target,
            resolved_path,
            kind,
            error,
            identity: identity_text(),
            mount: "unknown".to_string(),
            capacity_blocks: "unavailable".to_string(),
            capacity_inodes: "unavailable".to_string(),
            limits,
        }
    }

    fn with_space(
        target: WriteTarget,
        resolved_path: PathBuf,
        kind: FailureKind,
        error: String,
        limits: Limits,
        space: &SpaceInfo,
    ) -> Self {
        Self {
            target,
            resolved_path,
            kind,
            error,
            identity: identity_text(),
            mount: space.mount.clone(),
            capacity_blocks: space.capacity_blocks_text(&limits),
            capacity_inodes: space.capacity_inodes_text(&limits),
            limits,
        }
    }

    fn path(&self) -> &Path {
        if self.resolved_path.as_os_str().is_empty() {
            &self.target.path
        } else {
            &self.resolved_path
        }
    }
}

impl fmt::Display for PreflightFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "target={} path={} kind={} error={} identity={} mount=[{}] capacity_blocks=[{}] capacity_inodes=[{}] limits=[{}]",
            self.target.label,
            self.path().display(),
            self.kind.as_str(),
            truncate_chars(&self.error, 400),
            self.identity,
            truncate_chars(&self.mount, 320),
            truncate_chars(&self.capacity_blocks, 400),
            truncate_chars(&self.capacity_inodes, 400),
            self.limits.source_text(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceInfo {
    pub mount: String,
    pub frsize: u64,
    pub bavail: u64,
    pub favail: u64,
    pub block_size: u64,
    pub files: u64,
}

impl SpaceInfo {
    pub fn available_bytes(&self) -> Option<u64> {
        self.bavail.checked_mul(self.frsize)
    }

    fn available_bytes_saturating(&self) -> u64 {
        self.bavail.saturating_mul(self.frsize)
    }

    fn capacity_blocks_text(&self, limits: &Limits) -> String {
        format!(
            "available_bytes={} bavail={} frsize={} min_free_bytes={}",
            self.available_bytes_saturating(),
            self.bavail,
            self.frsize,
            limits.min_free_bytes
        )
    }

    fn capacity_inodes_text(&self, limits: &Limits) -> String {
        format!(
            "available_inodes={} favail={} files={} min_free_inodes={}",
            self.favail, self.favail, self.files, limits.min_free_inodes
        )
    }
}

fn runner_basename(runner: &str) -> &str {
    Path::new(runner)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(runner)
}

fn is_trae_runner(runner: &str) -> bool {
    let name = runner_basename(runner);
    name == "traex" || name == "traecli" || name.starts_with("trae")
}

fn is_pi_runner(runner: &str) -> bool {
    let name = runner_basename(runner);
    name == "pi" || name.starts_with("pi-")
}

/// Build the ordered list of directories the launched CLI and Relay will write
/// in this process environment. Runner-specific home directories are resolved
/// from the actual HOME value; missing HOME becomes an explicit unresolved
/// target so launch fails closed instead of guessing a path.
pub fn write_targets(
    runner: &str,
    workdir: &str,
    session_dir: &str,
    env: &LaunchEnv,
) -> Vec<WriteTarget> {
    let workdir_path = PathBuf::from(workdir);
    let scratch = if workdir.is_empty() {
        PathBuf::new()
    } else {
        workdir_path.join(".tmp")
    };
    let mut targets = vec![
        WriteTarget::new("slot-worktree", workdir_path),
        WriteTarget::new("slot-scratch", scratch),
        WriteTarget::new("slot-session-state", PathBuf::from(session_dir)),
        WriteTarget::new("background-output", env.temp_dir.clone()),
    ];
    if is_trae_runner(runner) {
        match &env.home {
            Some(home) => {
                let cli = home.join(".trae").join("cli");
                targets.push(WriteTarget::new("trae-session", cli.join("sessions")));
                targets.push(WriteTarget::new("trae-artifact", cli.clone()));
                targets.push(WriteTarget::new("trae-tmp", cli.join("tmp")));
            }
            None => {
                targets.push(WriteTarget::missing("trae-session", "HOME"));
                targets.push(WriteTarget::missing("trae-artifact", "HOME"));
                targets.push(WriteTarget::missing("trae-tmp", "HOME"));
            }
        }
    } else if is_pi_runner(runner) {
        match &env.home {
            Some(home) => targets.push(WriteTarget::new(
                "pi-agent-state",
                home.join(".pi").join("agent"),
            )),
            None => targets.push(WriteTarget::missing("pi-agent-state", "HOME")),
        }
    }
    targets
}

/// Resolve relative paths and symlinks using the nearest existing ancestor so
/// each target is checked against the filesystem it will actually write to.
fn resolve_path(target: &WriteTarget, env: &LaunchEnv) -> io::Result<PathBuf> {
    if let Some(var) = target.missing_env {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing required environment variable {}", var),
        ));
    }
    if target.path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path is empty",
        ));
    }
    let absolute = if target.path.is_absolute() {
        target.path.clone()
    } else {
        env.cwd.join(&target.path)
    };
    let mut existing = absolute.as_path();
    let mut suffix: Vec<OsString> = Vec::new();
    loop {
        match fs::metadata(existing) {
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if let Ok(meta) = fs::symlink_metadata(existing) {
                    if meta.file_type().is_symlink() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("broken symlink at {}", existing.display()),
                        ));
                    }
                }
                let Some(name) = existing.file_name() else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "target path has no existing ancestor",
                    ));
                };
                suffix.push(name.to_os_string());
                match existing.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => existing = parent,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            "target path has no existing ancestor",
                        ));
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }
    let mut resolved = fs::canonicalize(existing)?;
    for name in suffix.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

fn nearest_existing(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    loop {
        if current.exists() {
            return current;
        }
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent.to_path_buf(),
            _ => return PathBuf::from("/"),
        }
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

fn identity_text() -> String {
    match fs::metadata("/proc/self") {
        Ok(meta) => format!("uid={} gid={}", meta.uid(), meta.gid()),
        Err(_) => "identity=unknown".to_string(),
    }
}

fn probe_file_name() -> String {
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        ".relay-write-preflight-{}-{}-{}.tmp",
        std::process::id(),
        nanos,
        seq
    )
}

#[repr(C)]
struct StatVfs {
    f_bsize: c_ulong,
    f_frsize: c_ulong,
    f_blocks: c_ulong,
    f_bfree: c_ulong,
    f_bavail: c_ulong,
    f_files: c_ulong,
    f_ffree: c_ulong,
    f_favail: c_ulong,
    f_fsid: c_ulong,
    f_flag: c_ulong,
    f_namemax: c_ulong,
    __f_spare: [c_int; 6],
}

extern "C" {
    fn statvfs(path: *const c_char, buf: *mut StatVfs) -> c_int;
}

fn read_statvfs(path: &Path) -> io::Result<StatVfs> {
    let path_c = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "path contains an interior NUL")
    })?;
    let mut buf = std::mem::MaybeUninit::<StatVfs>::zeroed();
    // SAFETY: path_c is a valid NUL-terminated C string and buf is writable
    // storage matching the glibc statvfs layout verified for this target.
    let rc = unsafe { statvfs(path_c.as_ptr(), buf.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: rc == 0 means statvfs initialized every field of the buffer.
    Ok(unsafe { buf.assume_init() })
}

fn decode_mount_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value = ((bytes[i + 1] - b'0') as u16) * 64
                + ((bytes[i + 2] - b'0') as u16) * 8
                + ((bytes[i + 3] - b'0') as u16);
            out.push(value as u8);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn mount_prefix_len(mount_point: &str, path: &str) -> Option<usize> {
    if mount_point == "/" {
        return Some(0);
    }
    if path == mount_point {
        return Some(mount_point.len());
    }
    if path.starts_with(mount_point) && path.as_bytes().get(mount_point.len()) == Some(&b'/') {
        return Some(mount_point.len());
    }
    None
}

/// Read the effective mount point/source/fstype for `path` from the current
/// mount namespace's own mountinfo table.
fn mount_info_via_proc(path: &Path) -> io::Result<String> {
    let text = fs::read_to_string("/proc/self/mountinfo")?;
    let path_text = path.to_string_lossy();
    let mut best: Option<(usize, String)> = None;
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let Some(separator) = parts.iter().position(|part| *part == "-") else {
            continue;
        };
        if separator + 2 >= parts.len() {
            continue;
        }
        let mount_point = decode_mount_field(parts.get(4).copied().unwrap_or(""));
        let Some(length) = mount_prefix_len(&mount_point, &path_text) else {
            continue;
        };
        let fs_type = decode_mount_field(parts[separator + 1]);
        let source = decode_mount_field(parts[separator + 2]);
        if best
            .as_ref()
            .map(|(best_len, _)| length > *best_len)
            .unwrap_or(true)
        {
            best = Some((
                length,
                format!(
                    "target={} source={} fstype={}",
                    mount_point, source, fs_type
                ),
            ));
        }
    }
    best.map(|(_, description)| description).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no mount entry for {}", path.display()),
        )
    })
}

pub trait PreflightOps {
    fn space(&mut self, path: &Path) -> io::Result<SpaceInfo>;
    fn probe_file(&mut self, path: &Path, payload: &[u8]) -> Result<(), ProbeError>;
}

#[derive(Default)]
pub struct NativeOps;

impl PreflightOps for NativeOps {
    fn space(&mut self, path: &Path) -> io::Result<SpaceInfo> {
        let existing = nearest_existing(path);
        let stats = read_statvfs(&existing)?;
        let mount = mount_info_via_proc(&existing)?;
        let frsize = if stats.f_frsize != 0 {
            stats.f_frsize
        } else {
            stats.f_bsize
        } as u64;
        Ok(SpaceInfo {
            mount,
            frsize,
            bavail: stats.f_bavail as u64,
            favail: stats.f_favail as u64,
            block_size: stats.f_bsize as u64,
            files: stats.f_files as u64,
        })
    }

    fn probe_file(&mut self, path: &Path, payload: &[u8]) -> Result<(), ProbeError> {
        let mut fs = NativeProbeFs;
        probe_file_with(&mut fs, path, payload)
    }
}

pub trait ProbeFile {
    fn write_once(&mut self, buf: &[u8]) -> io::Result<usize>;
    fn sync_all(&mut self) -> io::Result<()>;
    fn read_back(&mut self, max_bytes: usize) -> io::Result<Vec<u8>>;
}

pub trait ProbeFs {
    type File: ProbeFile;
    fn create_exclusive(&mut self, path: &Path) -> io::Result<Self::File>;
    fn remove_file(&mut self, path: &Path) -> io::Result<()>;
}

struct NativeProbeFile {
    file: File,
    path: PathBuf,
}

impl ProbeFile for NativeProbeFile {
    fn write_once(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn read_back(&mut self, max_bytes: usize) -> io::Result<Vec<u8>> {
        let file = File::open(&self.path)?;
        let mut data = Vec::new();
        file.take(max_bytes as u64).read_to_end(&mut data)?;
        Ok(data)
    }
}

struct NativeProbeFs;

impl ProbeFs for NativeProbeFs {
    type File = NativeProbeFile;

    fn create_exclusive(&mut self, path: &Path) -> io::Result<Self::File> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(NativeProbeFile {
            file,
            path: path.to_path_buf(),
        })
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

/// Exclusive bounded write/read-back probe. Only the file successfully created
/// by this probe is removed; if exclusive creation fails, the pre-existing path
/// is never touched.
pub fn probe_file_with<F: ProbeFs>(
    fs: &mut F,
    path: &Path,
    payload: &[u8],
) -> Result<(), ProbeError> {
    let mut file = fs
        .create_exclusive(path)
        .map_err(|err| ProbeError::io(FailureKind::WriteOpen, err))?;
    let outcome = (|| -> Result<(), ProbeError> {
        let written = file
            .write_once(payload)
            .map_err(|err| ProbeError::io(FailureKind::Write, err))?;
        if written != payload.len() {
            return Err(ProbeError::msg(
                FailureKind::ShortWrite,
                format!(
                    "short write: wrote {} of {} bounded bytes",
                    written,
                    payload.len()
                ),
            ));
        }
        file.sync_all()
            .map_err(|err| ProbeError::io(FailureKind::Sync, err))?;
        let read_back = file
            .read_back(payload.len() + 1)
            .map_err(|err| ProbeError::io(FailureKind::ReadBack, err))?;
        if read_back.len() != payload.len() {
            return Err(ProbeError::msg(
                FailureKind::ReadBack,
                format!(
                    "read-back length mismatch: expected {} bytes, got {}",
                    payload.len(),
                    read_back.len()
                ),
            ));
        }
        if read_back != payload {
            return Err(ProbeError::msg(
                FailureKind::ReadBack,
                "read-back content mismatch",
            ));
        }
        Ok(())
    })();
    drop(file);
    let removed = fs.remove_file(path);
    match (outcome, removed) {
        (Err(err), _) => Err(err),
        (Ok(()), Err(err)) => Err(ProbeError::io(FailureKind::Cleanup, err)),
        (Ok(()), Ok(())) => Ok(()),
    }
}

struct ResolvedTarget {
    target: WriteTarget,
    path: PathBuf,
    space: SpaceInfo,
}

/// Resolve every target, check each target's own mount capacity, then write
/// one bounded exclusive probe per target. Resolution and capacity checks run
/// before any probe write or directory creation, so low-space targets block
/// without creating files.
pub fn run_preflight<O: PreflightOps>(
    targets: &[WriteTarget],
    env: &LaunchEnv,
    limits: &Limits,
    ops: &mut O,
) -> Result<Vec<ProbeReceipt>, Box<PreflightFailure>> {
    let mut resolved = Vec::with_capacity(targets.len());
    for target in targets {
        match resolve_path(target, env) {
            Ok(path) => resolved.push((target.clone(), path)),
            Err(err) => {
                return Err(Box::new(PreflightFailure::without_space(
                    target.clone(),
                    PathBuf::new(),
                    FailureKind::Resolution,
                    err.to_string(),
                    *limits,
                )));
            }
        }
    }

    let mut checked = Vec::with_capacity(resolved.len());
    for (target, path) in resolved {
        let space = match ops.space(&path) {
            Ok(space) => space,
            Err(err) => {
                return Err(Box::new(PreflightFailure::without_space(
                    target,
                    path,
                    FailureKind::CapacityRead,
                    err.to_string(),
                    *limits,
                )));
            }
        };
        let Some(available_bytes) = space.available_bytes() else {
            let error = format!(
                "available block byte calculation overflow: bavail={} frsize={}",
                space.bavail, space.frsize
            );
            return Err(Box::new(PreflightFailure::with_space(
                target,
                path,
                FailureKind::CapacityRead,
                error,
                *limits,
                &space,
            )));
        };
        if available_bytes < limits.min_free_bytes {
            let error = format!(
                "available blocks below headroom: {} bytes available < {} bytes required",
                available_bytes, limits.min_free_bytes
            );
            return Err(Box::new(PreflightFailure::with_space(
                target,
                path,
                FailureKind::LowBlocks,
                error,
                *limits,
                &space,
            )));
        }
        if space.favail < limits.min_free_inodes {
            let error = format!(
                "available inodes below headroom: {} available < {} required",
                space.favail, limits.min_free_inodes
            );
            return Err(Box::new(PreflightFailure::with_space(
                target,
                path,
                FailureKind::LowInodes,
                error,
                *limits,
                &space,
            )));
        }
        checked.push(ResolvedTarget {
            target,
            path,
            space,
        });
    }

    let mut receipts = Vec::with_capacity(checked.len());
    for item in checked {
        let ResolvedTarget {
            target,
            path,
            space,
            ..
        } = item;
        if let Err(err) = fs::create_dir_all(&path) {
            return Err(Box::new(PreflightFailure::with_space(
                target,
                path,
                FailureKind::PrepareDir,
                err.to_string(),
                *limits,
                &space,
            )));
        }
        let probe_path = path.join(probe_file_name());
        if let Err(probe_err) = ops.probe_file(&probe_path, PROBE_PAYLOAD) {
            let error = format!(
                "{} (probe={})",
                probe_err.error,
                probe_path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            );
            return Err(Box::new(PreflightFailure::with_space(
                target,
                path,
                probe_err.kind,
                error,
                *limits,
                &space,
            )));
        }
        let available_bytes = space.available_bytes_saturating();
        receipts.push(ProbeReceipt {
            label: target.label,
            path,
            mount: space.mount,
            available_bytes,
            available_inodes: space.favail,
        });
    }
    Ok(receipts)
}

/// Production entry point called by `run_cli` before any runner helper command
/// or CLI spawn.
pub fn check_launch(
    runner: &str,
    workdir: &str,
    session_dir: &str,
    limits: Limits,
) -> Result<Vec<ProbeReceipt>, Box<PreflightFailure>> {
    let env = match LaunchEnv::from_process() {
        Ok(env) => env,
        Err(err) => {
            return Err(Box::new(PreflightFailure::without_space(
                WriteTarget::new("launch-env", PathBuf::new()),
                PathBuf::new(),
                FailureKind::Environment,
                err.to_string(),
                limits,
            )));
        }
    };
    let targets = write_targets(runner, workdir, session_dir, &env);
    let mut ops = NativeOps;
    run_preflight(&targets, &env, &limits, &mut ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "relay-preflight-test-{}-{}-{}",
            std::process::id(),
            tag,
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn healthy_space(mount: &str) -> SpaceInfo {
        SpaceInfo {
            mount: mount.to_string(),
            frsize: 4096,
            bavail: 1_000_000,
            favail: 1_000_000,
            block_size: 4096,
            files: 1_000_000,
        }
    }

    fn fixture_env(base: &Path, home: Option<PathBuf>) -> LaunchEnv {
        LaunchEnv {
            home,
            temp_dir: base.join("background"),
            cwd: base.to_path_buf(),
        }
    }

    fn leftover_probe_count(dir: &Path) -> usize {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".relay-write-preflight-")
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    type FakeSpaceFn = Box<dyn FnMut(&Path) -> io::Result<SpaceInfo>>;
    type FakeProbeFn = Box<dyn FnMut(&Path, &[u8]) -> Result<(), ProbeError>>;

    struct FakeOps {
        space: FakeSpaceFn,
        probe: FakeProbeFn,
        space_calls: Vec<PathBuf>,
        probe_calls: Vec<PathBuf>,
    }

    impl FakeOps {
        fn new<S, P>(space: S, probe: P) -> Self
        where
            S: FnMut(&Path) -> io::Result<SpaceInfo> + 'static,
            P: FnMut(&Path, &[u8]) -> Result<(), ProbeError> + 'static,
        {
            Self {
                space: Box::new(space),
                probe: Box::new(probe),
                space_calls: Vec::new(),
                probe_calls: Vec::new(),
            }
        }
    }

    impl PreflightOps for FakeOps {
        fn space(&mut self, path: &Path) -> io::Result<SpaceInfo> {
            self.space_calls.push(path.to_path_buf());
            (self.space)(path)
        }

        fn probe_file(&mut self, path: &Path, payload: &[u8]) -> Result<(), ProbeError> {
            self.probe_calls.push(path.to_path_buf());
            (self.probe)(path, payload)
        }
    }

    fn test_targets(workdir: &str, session: &str) -> Vec<WriteTarget> {
        vec![
            WriteTarget::new("slot-worktree", PathBuf::from(workdir)),
            WriteTarget::new("slot-session-state", PathBuf::from(session)),
        ]
    }

    #[test]
    fn trae_and_pi_targets_include_real_session_background_and_scratch_paths() {
        let temp = PathBuf::from("/tmp/background");
        let home = PathBuf::from("/home/test");
        let env = LaunchEnv {
            home: Some(home.clone()),
            temp_dir: temp.clone(),
            cwd: PathBuf::from("/work"),
        };
        let trae = write_targets(
            "/usr/local/bin/traex",
            "/tmp/slot",
            "/tmp/relay-state",
            &env,
        );
        let labels: Vec<&str> = trae.iter().map(|target| target.label).collect();
        assert_eq!(
            labels,
            vec![
                "slot-worktree",
                "slot-scratch",
                "slot-session-state",
                "background-output",
                "trae-session",
                "trae-artifact",
                "trae-tmp"
            ]
        );
        assert_eq!(trae[1].path, PathBuf::from("/tmp/slot/.tmp"));
        assert_eq!(trae[3].path, temp);
        assert_eq!(trae[4].path, home.join(".trae/cli/sessions"));
        assert_eq!(trae[5].path, home.join(".trae/cli"));
        assert_eq!(trae[6].path, home.join(".trae/cli/tmp"));

        let pi = write_targets("pi", "/tmp/slot", "/tmp/relay-state", &env);
        let pi_labels: Vec<&str> = pi.iter().map(|target| target.label).collect();
        assert_eq!(
            pi_labels,
            vec![
                "slot-worktree",
                "slot-scratch",
                "slot-session-state",
                "background-output",
                "pi-agent-state"
            ]
        );
        assert_eq!(pi[4].path, home.join(".pi/agent"));
    }

    #[test]
    fn missing_home_blocks_resolution_before_any_probe_or_launch() {
        let base = temp_test_dir("missing-home");
        let env = fixture_env(&base, None);
        let targets = write_targets(
            "pi",
            base.join("slot").to_str().unwrap(),
            base.join("sess").to_str().unwrap(),
            &env,
        );
        let mut ops = FakeOps::new(|_| Ok(healthy_space("test-mount")), |_, _| Ok(()));
        let failure = run_preflight(&targets, &env, &Limits::default(), &mut ops)
            .expect_err("missing HOME must block pi-agent-state resolution");
        assert_eq!(failure.kind, FailureKind::Resolution);
        assert_eq!(failure.target.label, "pi-agent-state");
        assert!(failure.error.contains("HOME"), "{}", failure.error);
        assert!(failure.mount == "unknown");
        assert!(failure.capacity_blocks.contains("unavailable"));
        assert_eq!(ops.probe_calls.len(), 0);
        assert_eq!(ops.space_calls.len(), 0);
        let marker = base.join("launched.marker");
        assert!(!marker.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn low_available_blocks_blocks_before_probe_and_fake_runner_stays_zero() {
        let base = temp_test_dir("low-blocks");
        let env = fixture_env(&base, Some(base.join("home")));
        let targets = test_targets(
            base.join("slot").to_str().unwrap(),
            base.join("sess").to_str().unwrap(),
        );
        let mut ops = FakeOps::new(
            |_| {
                let mut space = healthy_space("mount-a");
                space.bavail = 16;
                space.frsize = 4096;
                Ok(space)
            },
            |_, _| Ok(()),
        );
        let marker_path = base.join("launched.marker");
        let failure = match run_preflight(&targets, &env, &Limits::default(), &mut ops) {
            Ok(_) => {
                fs::write(&marker_path, "launched").unwrap();
                panic!("low blocks must reject before fake runner spawn");
            }
            Err(failure) => failure,
        };
        assert!(
            !marker_path.exists(),
            "fake runner launch marker must stay absent"
        );
        assert_eq!(failure.kind, FailureKind::LowBlocks);
        assert_eq!(failure.target.label, "slot-worktree");
        assert!(
            failure.error.contains("below headroom"),
            "{}",
            failure.error
        );
        assert!(failure.mount.contains("mount-a"), "{}", failure.mount);
        assert!(
            failure.capacity_blocks.contains("bavail=16"),
            "{}",
            failure.capacity_blocks
        );
        assert!(
            failure.capacity_blocks.contains("min_free_bytes=536870912"),
            "{}",
            failure.capacity_blocks
        );
        assert!(failure.limits.source_text().contains(THRESHOLD_SOURCE));
        assert!(failure.to_string().contains("kind=low-blocks"));
        assert_eq!(
            ops.probe_calls.len(),
            0,
            "capacity rejection must not write probes"
        );
        assert!(
            !base.join("slot").exists(),
            "capacity rejection must not create target dirs"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn low_available_inodes_blocks_before_probe() {
        let base = temp_test_dir("low-inodes");
        let env = fixture_env(&base, Some(base.join("home")));
        let targets = test_targets(
            base.join("slot").to_str().unwrap(),
            base.join("sess").to_str().unwrap(),
        );
        let mut ops = FakeOps::new(
            |_| {
                let mut space = healthy_space("mount-inode");
                space.favail = 12;
                Ok(space)
            },
            |_, _| Ok(()),
        );
        let failure = run_preflight(&targets, &env, &Limits::default(), &mut ops)
            .expect_err("low inodes must fail");
        assert_eq!(failure.kind, FailureKind::LowInodes);
        assert!(
            failure.error.contains("available inodes below headroom"),
            "{}",
            failure.error
        );
        assert!(
            failure.capacity_inodes.contains("favail=12"),
            "{}",
            failure.capacity_inodes
        );
        assert!(
            failure.capacity_inodes.contains("min_free_inodes=65536"),
            "{}",
            failure.capacity_inodes
        );
        assert_eq!(ops.probe_calls.len(), 0);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn split_mount_capacity_is_checked_per_target_mount() {
        let base = temp_test_dir("split-mount");
        let env = fixture_env(&base, Some(base.join("home")));
        let mnt_a = base.join("mnt-a").join("work");
        let mnt_b = base.join("mnt-b").join("work");
        let targets = vec![
            WriteTarget::new("slot-worktree", mnt_a.clone()),
            WriteTarget::new("slot-scratch", mnt_b.join(".tmp")),
        ];
        let mut ops = FakeOps::new(
            move |path| {
                if path.starts_with(&mnt_b) {
                    let mut space = healthy_space("target=mount-b source=/dev/vdb fstype=ext4");
                    space.bavail = 0;
                    Ok(space)
                } else {
                    Ok(healthy_space("target=mount-a source=/dev/vda fstype=ext4"))
                }
            },
            |_, _| Ok(()),
        );
        let failure = run_preflight(&targets, &env, &Limits::default(), &mut ops)
            .expect_err("second mount must be rejected independently");
        assert_eq!(failure.kind, FailureKind::LowBlocks);
        assert_eq!(failure.target.label, "slot-scratch");
        assert!(failure.mount.contains("mount-b"), "{}", failure.mount);
        assert_eq!(ops.space_calls.len(), 2, "both mounts must be checked");
        assert_eq!(
            ops.probe_calls.len(),
            0,
            "capacity pass must finish before probes"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn injected_write_failure_reports_errno_mount_capacity_and_blocks_launch() {
        let base = temp_test_dir("write-fail");
        let env = fixture_env(&base, Some(base.join("home")));
        let targets = vec![
            WriteTarget::new("slot-worktree", base.join("slot")),
            WriteTarget::new("slot-session-state", base.join("session")),
        ];
        let session_dir = base.join("session");
        let mut ops = FakeOps::new(
            |_| {
                Ok(healthy_space(
                    "target=test-mount source=/dev/vda2 fstype=ext4",
                ))
            },
            move |path, _| {
                if path.starts_with(&session_dir) {
                    Err(ProbeError::io(
                        FailureKind::Write,
                        io::Error::from_raw_os_error(28),
                    ))
                } else {
                    Ok(())
                }
            },
        );
        let marker = base.join("launched.marker");
        let outcome = run_preflight(&targets, &env, &Limits::default(), &mut ops);
        if outcome.is_ok() {
            fs::write(&marker, "launched").unwrap();
        }
        assert!(
            !marker.exists(),
            "write failure must stop fake runner spawn"
        );
        let failure = outcome.expect_err("write ENOSPC must fail");
        assert_eq!(failure.kind, FailureKind::Write);
        assert_eq!(failure.target.label, "slot-session-state");
        assert!(
            failure.error.contains("No space left on device"),
            "{}",
            failure.error
        );
        assert!(failure.error.contains("28"), "{}", failure.error);
        assert!(failure.mount.contains("test-mount"), "{}", failure.mount);
        assert!(
            failure.capacity_blocks.contains("min_free_bytes"),
            "{}",
            failure.capacity_blocks
        );
        assert!(
            failure.capacity_inodes.contains("min_free_inodes"),
            "{}",
            failure.capacity_inodes
        );
        assert_eq!(
            ops.probe_calls.len(),
            2,
            "first target probed healthy, second failed"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FakeBehavior {
        Healthy,
        ShortWrite,
        WrongReadBack,
        ShortReadBack,
        CreateExists,
        RemoveFails,
    }

    struct FakeFile {
        behavior: FakeBehavior,
        stored: Vec<u8>,
    }

    impl ProbeFile for FakeFile {
        fn write_once(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.behavior {
                FakeBehavior::ShortWrite => {
                    self.stored
                        .extend_from_slice(&buf[..buf.len().saturating_sub(1)]);
                    Ok(buf.len().saturating_sub(1))
                }
                _ => {
                    self.stored.extend_from_slice(buf);
                    Ok(buf.len())
                }
            }
        }

        fn sync_all(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn read_back(&mut self, max_bytes: usize) -> io::Result<Vec<u8>> {
            match self.behavior {
                FakeBehavior::WrongReadBack => {
                    let mut data = self.stored.clone();
                    if let Some(first) = data.first_mut() {
                        *first ^= 0xff;
                    }
                    Ok(data)
                }
                FakeBehavior::ShortReadBack => {
                    let mut data = self.stored.clone();
                    data.pop();
                    Ok(data)
                }
                _ => {
                    let mut data = self.stored.clone();
                    data.truncate(max_bytes);
                    Ok(data)
                }
            }
        }
    }

    struct FakeFs {
        behavior: FakeBehavior,
        removes: usize,
        creates: usize,
    }

    impl ProbeFs for FakeFs {
        type File = FakeFile;

        fn create_exclusive(&mut self, _path: &Path) -> io::Result<Self::File> {
            self.creates += 1;
            if self.behavior == FakeBehavior::CreateExists {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "probe path already exists",
                ));
            }
            Ok(FakeFile {
                behavior: self.behavior,
                stored: Vec::new(),
            })
        }

        fn remove_file(&mut self, _path: &Path) -> io::Result<()> {
            self.removes += 1;
            if self.behavior == FakeBehavior::RemoveFails {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "remove failed",
                ));
            }
            Ok(())
        }
    }

    #[test]
    fn healthy_fake_probe_succeeds_and_removes_only_own_file() {
        let path = PathBuf::from("/tmp/healthy-probe");
        let mut fs = FakeFs {
            behavior: FakeBehavior::Healthy,
            removes: 0,
            creates: 0,
        };
        probe_file_with(&mut fs, &path, PROBE_PAYLOAD).expect("healthy fake probe must pass");
        assert_eq!(fs.creates, 1);
        assert_eq!(fs.removes, 1);
    }

    #[test]
    fn short_write_and_readback_failures_are_detected_and_own_probe_removed() {
        let path = PathBuf::from("/tmp/fake-probe");
        let mut short_fs = FakeFs {
            behavior: FakeBehavior::ShortWrite,
            removes: 0,
            creates: 0,
        };
        let err = probe_file_with(&mut short_fs, &path, PROBE_PAYLOAD)
            .expect_err("short write must fail");
        assert_eq!(err.kind, FailureKind::ShortWrite);
        assert!(
            err.error.to_string().contains("short write"),
            "{}",
            err.error
        );
        assert_eq!(
            short_fs.removes, 1,
            "own probe must be removed after short write"
        );

        let mut wrong_fs = FakeFs {
            behavior: FakeBehavior::WrongReadBack,
            removes: 0,
            creates: 0,
        };
        let err =
            probe_file_with(&mut wrong_fs, &path, PROBE_PAYLOAD).expect_err("mismatch must fail");
        assert_eq!(err.kind, FailureKind::ReadBack);
        assert!(err.error.to_string().contains("mismatch"), "{}", err.error);
        assert_eq!(wrong_fs.removes, 1);

        let mut short_read_fs = FakeFs {
            behavior: FakeBehavior::ShortReadBack,
            removes: 0,
            creates: 0,
        };
        let err = probe_file_with(&mut short_read_fs, &path, PROBE_PAYLOAD)
            .expect_err("short read must fail");
        assert_eq!(err.kind, FailureKind::ReadBack);
        assert!(
            err.error.to_string().contains("length mismatch"),
            "{}",
            err.error
        );
        assert_eq!(short_read_fs.removes, 1);
    }

    #[test]
    fn exclusive_create_failure_never_removes_existing_path_and_cleanup_failure_is_reported() {
        let path = PathBuf::from("/tmp/existing-probe");
        let mut existing_fs = FakeFs {
            behavior: FakeBehavior::CreateExists,
            removes: 0,
            creates: 0,
        };
        let err = probe_file_with(&mut existing_fs, &path, PROBE_PAYLOAD)
            .expect_err("create_new must fail");
        assert_eq!(err.kind, FailureKind::WriteOpen);
        assert_eq!(existing_fs.creates, 1);
        assert_eq!(
            existing_fs.removes, 0,
            "must not remove a pre-existing file it did not create"
        );

        let mut cleanup_fs = FakeFs {
            behavior: FakeBehavior::RemoveFails,
            removes: 0,
            creates: 0,
        };
        let err = probe_file_with(&mut cleanup_fs, &path, PROBE_PAYLOAD)
            .expect_err("cleanup failure must surface");
        assert_eq!(err.kind, FailureKind::Cleanup);
        assert_eq!(cleanup_fs.removes, 1);
    }

    #[test]
    fn healthy_fixture_with_real_native_probes_launches_fake_runner_once_and_preserves_sentinels() {
        let base = temp_test_dir("healthy");
        let worktree = base.join("worktree");
        let session = base.join("session");
        let home = base.join("home");
        let background = base.join("background");
        let bin = base.join("bin");
        for dir in [&worktree, &session, &home, &background, &bin] {
            fs::create_dir_all(dir).unwrap();
        }
        let scratch_real = base.join("shared-scratch");
        fs::create_dir_all(&scratch_real).unwrap();
        std::os::unix::fs::symlink(&scratch_real, worktree.join(".tmp")).unwrap();
        let sentinels = vec![
            worktree.join("sentinel.txt"),
            session.join("sentinel.txt"),
            background.join("sentinel.txt"),
            home.join(".pi/agent/sentinel.txt"),
            scratch_real.join("sentinel.txt"),
        ];
        for sentinel in &sentinels {
            if let Some(parent) = sentinel.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(sentinel, "keep").unwrap();
        }
        let marker = base.join("launched.marker");
        let fake_runner = bin.join("fake-runner");
        fs::write(
            &fake_runner,
            format!(
                "#!/usr/bin/env bash\nprintf 'launched' >> '{}'\n",
                marker.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_runner, fs::Permissions::from_mode(0o755)).unwrap();

        let env = fixture_env(&base, Some(home.clone()));
        let targets = write_targets(
            "pi",
            worktree.to_str().unwrap(),
            session.to_str().unwrap(),
            &env,
        );
        let mut ops = NativeOps;
        let receipts = run_preflight(&targets, &env, &Limits::default(), &mut ops)
            .expect("healthy fixture should pass real native capacity and probe checks");
        let scratch_receipt = receipts
            .iter()
            .find(|receipt| receipt.label == "slot-scratch")
            .expect("scratch receipt");
        assert_eq!(
            scratch_receipt.path,
            fs::canonicalize(&scratch_real).unwrap(),
            "symlinked scratch must resolve to the real target directory"
        );
        for receipt in &receipts {
            assert!(
                !receipt.mount.is_empty(),
                "mount must be reported for {}",
                receipt.label
            );
            assert!(receipt.available_bytes >= MIN_FREE_BYTES);
            assert!(receipt.available_inodes >= MIN_FREE_INODES);
        }
        let status = std::process::Command::new(&fake_runner)
            .status()
            .expect("fake runner spawn");
        assert!(status.success());
        assert_eq!(fs::read_to_string(&marker).unwrap(), "launched");
        assert_eq!(
            fs::read_to_string(&marker)
                .unwrap()
                .matches("launched")
                .count(),
            1
        );
        for sentinel in &sentinels {
            assert!(
                sentinel.exists(),
                "healthy gate must not clean up {}",
                sentinel.display()
            );
            assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
        }
        assert_eq!(leftover_probe_count(&worktree), 0);
        assert_eq!(leftover_probe_count(&scratch_real), 0);
        assert_eq!(leftover_probe_count(&session), 0);
        assert_eq!(leftover_probe_count(&background), 0);
        assert_eq!(leftover_probe_count(&home.join(".pi/agent")), 0);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn probe_error_from_readback_blocks_launch_with_readback_kind() {
        let base = temp_test_dir("readback-fail");
        let env = fixture_env(&base, Some(base.join("home")));
        let targets = test_targets(
            base.join("slot").to_str().unwrap(),
            base.join("sess").to_str().unwrap(),
        );
        let mut ops = FakeOps::new(
            |_| Ok(healthy_space("mount-readback")),
            |_, _| {
                Err(ProbeError::msg(
                    FailureKind::ReadBack,
                    "read-back content mismatch",
                ))
            },
        );
        let failure = run_preflight(&targets, &env, &Limits::default(), &mut ops)
            .expect_err("readback failure must fail");
        assert_eq!(failure.kind, FailureKind::ReadBack);
        assert!(failure.error.contains("mismatch"), "{}", failure.error);
        assert_eq!(ops.probe_calls.len(), 1);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn native_space_reports_actual_unprivileged_units_and_mount() {
        let base = temp_test_dir("native-space");
        let mut ops = NativeOps;
        let space = ops.space(&base).expect("native statvfs and mountinfo");
        assert!(!space.mount.is_empty());
        assert!(space.mount.contains("target="), "{}", space.mount);
        assert!(space.frsize > 0);
        assert_eq!(
            space.available_bytes(),
            Some(space.bavail.saturating_mul(space.frsize))
        );
        assert!(space.favail <= space.files);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn probe_payload_is_small_and_bounded() {
        assert!(PROBE_PAYLOAD.len() <= 128);
        assert!(PROBE_PAYLOAD.ends_with(b"\n"));
    }
}
