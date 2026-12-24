//! Launch-time write-target preflight for runner processes.
//!
//! Relay launches CLIs that persist sessions, artifacts and output under their
//! own identity. A worktree with free space does not prove the Trae session tree
//! or the Relay state directory is writable. Probe every launch target with a
//! small write/read-back before spawning the CLI; report mount and capacity on
//! failure and release the task instead of starting a doomed run.

use std::env;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTarget {
    pub label: &'static str,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReceipt {
    pub label: &'static str,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct PreflightFailure {
    pub target: WriteTarget,
    pub error: String,
    pub identity: String,
    pub mount: String,
    pub capacity_blocks: String,
    pub capacity_inodes: String,
}

impl fmt::Display for PreflightFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "target={} path={} error={} identity={} mount=[{}] capacity_blocks=[{}] capacity_inodes=[{}]",
            self.target.label,
            self.target.path.display(),
            self.error,
            self.identity,
            self.mount,
            self.capacity_blocks,
            self.capacity_inodes,
        )
    }
}

fn is_trae_runner(runner: &str) -> bool {
    Path::new(runner)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name == "traex" || name == "traecli" || name.starts_with("trae"))
        .unwrap_or(false)
}

pub fn trae_cli_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .map(|home| home.join(".trae").join("cli"))
}

/// Build the ordered list of directories the launched CLI and Relay will write.
/// The Trae session/artifact targets are only added for Trae runners; other
/// flavours persist their session state through `session_dir`.
pub fn write_targets(
    runner: &str,
    workdir: &str,
    session_dir: &str,
    trae_cli_dir: Option<&Path>,
) -> Vec<WriteTarget> {
    let mut targets = vec![
        WriteTarget {
            label: "slot-worktree",
            path: PathBuf::from(workdir),
        },
        WriteTarget {
            label: "slot-session-state",
            path: PathBuf::from(session_dir),
        },
    ];
    if is_trae_runner(runner) {
        if let Some(cli_dir) = trae_cli_dir {
            targets.push(WriteTarget {
                label: "trae-session",
                path: cli_dir.join("sessions"),
            });
            targets.push(WriteTarget {
                label: "trae-artifact",
                path: cli_dir.to_path_buf(),
            });
        }
    }
    targets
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

/// Create one small bounded probe file in `target.path`, flush it, read it
/// back and remove only that file. The caller's identity performs every write,
/// so permission, quota, read-only mount and ENOSPC behavior match the CLI.
pub fn probe_target(target: &WriteTarget) -> io::Result<()> {
    fs::create_dir_all(&target.path)?;
    let probe_path = target.path.join(probe_file_name());
    let payload = b"relay write preflight probe\n";
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_path)?;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        let read_back = fs::read(&probe_path)?;
        if read_back != payload {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "preflight probe read-back mismatch",
            ));
        }
        Ok(())
    })();
    let _ = fs::remove_file(&probe_path);
    result
}

fn nearest_existing(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    loop {
        if current.exists() {
            return current;
        }
        match current.parent() {
            Some(parent) if parent.as_os_str().is_empty() => return PathBuf::from("."),
            Some(parent) => current = parent.to_path_buf(),
            None => return PathBuf::from("."),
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

fn command_lines(program: &str, args: &[&str], max_chars: usize) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(truncate_chars(&lines.join(" | "), max_chars))
}

fn mount_info(ancestor: &Path) -> String {
    let ancestor_arg = ancestor.to_string_lossy();
    if let Some(found) = command_lines(
        "findmnt",
        &[
            "-T",
            ancestor_arg.as_ref(),
            "-n",
            "-o",
            "TARGET,SOURCE,FSTYPE",
        ],
        320,
    ) {
        return found;
    }
    let output = Command::new("df")
        .arg("-PB1")
        .arg(ancestor_arg.as_ref())
        .output();
    if let Ok(output) = output {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(line) = text.lines().nth(1) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 6 {
                    return truncate_chars(
                        &format!(
                            "target={} source={} fstype=unknown",
                            parts[parts.len() - 1],
                            parts[0]
                        ),
                        320,
                    );
                }
                return truncate_chars(line.trim(), 320);
            }
        }
    }
    "unknown".to_string()
}

fn identity_text() -> String {
    match fs::metadata("/proc/self") {
        Ok(meta) => format!("uid={} gid={}", meta.uid(), meta.gid()),
        Err(_) => "identity=unknown".to_string(),
    }
}

fn diagnose_failure(target: WriteTarget, error: io::Error) -> PreflightFailure {
    let ancestor = nearest_existing(&target.path);
    let ancestor_arg = ancestor.to_string_lossy();
    let mount = mount_info(&ancestor);
    let capacity_blocks = command_lines("df", &["-PB1", ancestor_arg.as_ref()], 400)
        .unwrap_or_else(|| "unknown".to_string());
    let capacity_inodes = command_lines("df", &["-iP", ancestor_arg.as_ref()], 400)
        .unwrap_or_else(|| "unknown".to_string());
    PreflightFailure {
        target,
        error: error.to_string(),
        identity: identity_text(),
        mount,
        capacity_blocks,
        capacity_inodes,
    }
}

/// Probe all targets in order. The first failing target produces a diagnostic
/// that names its path, error, effective identity, mount and capacity.
pub fn run_preflight<P>(
    targets: &[WriteTarget],
    probe: &mut P,
) -> Result<Vec<ProbeReceipt>, Box<PreflightFailure>>
where
    P: FnMut(&WriteTarget) -> io::Result<()>,
{
    let mut receipts = Vec::with_capacity(targets.len());
    for target in targets {
        match probe(target) {
            Ok(()) => receipts.push(ProbeReceipt {
                label: target.label,
                path: target.path.clone(),
            }),
            Err(error) => return Err(Box::new(diagnose_failure(target.clone(), error))),
        }
    }
    Ok(receipts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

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

    #[test]
    fn trae_targets_include_session_artifact_and_slots() {
        let cli = Path::new("/home/test/.trae/cli");
        let targets = write_targets(
            "/usr/local/bin/traex",
            "/tmp/slot-worktree",
            "/tmp/relay-state",
            Some(cli),
        );
        let labels: Vec<&str> = targets.iter().map(|target| target.label).collect();
        assert_eq!(
            labels,
            vec![
                "slot-worktree",
                "slot-session-state",
                "trae-session",
                "trae-artifact"
            ]
        );
        assert_eq!(targets[2].path, cli.join("sessions"));
        assert_eq!(targets[3].path, cli);

        let pi_targets = write_targets("pi", "/tmp/slot-worktree", "/tmp/relay-state", Some(cli));
        let pi_labels: Vec<&str> = pi_targets.iter().map(|target| target.label).collect();
        assert_eq!(pi_labels, vec!["slot-worktree", "slot-session-state"]);
    }

    #[test]
    fn injected_enospc_on_session_mount_blocks_launch_with_mount_and_capacity() {
        let base = temp_test_dir("enospc");
        let slot = base.join("slot");
        let session = base.join("session");
        fs::create_dir_all(&slot).unwrap();
        fs::create_dir_all(&session).unwrap();
        let targets = vec![
            WriteTarget {
                label: "slot-worktree",
                path: slot.clone(),
            },
            WriteTarget {
                label: "trae-session",
                path: session.clone(),
            },
        ];

        let mut slot_probed = false;
        let mut probe = |target: &WriteTarget| -> io::Result<()> {
            if target.label == "trae-session" {
                // Isolated ENOSPC injection on the session target while the
                // slot target remains a healthy real write/read-back probe.
                return Err(io::Error::from_raw_os_error(28));
            }
            if target.label == "slot-worktree" {
                slot_probed = true;
            }
            probe_target(target)
        };
        let mut launched = false;
        let outcome = match run_preflight(&targets, &mut probe) {
            Ok(_) => {
                launched = true;
                Ok(())
            }
            Err(failure) => Err(failure),
        };

        assert!(slot_probed, "healthy slot target must be probed first");
        assert!(
            !launched,
            "ENOSPC preflight failure must stop before CLI launch"
        );
        let failure = match outcome {
            Err(failure) => failure,
            Ok(()) => panic!("expected preflight failure"),
        };
        assert_eq!(failure.target.label, "trae-session");
        assert_eq!(failure.target.path, session);
        assert!(
            failure.error.contains("No space left on device") && failure.error.contains("28"),
            "unexpected error: {}",
            failure.error
        );
        assert!(!failure.identity.is_empty());
        assert!(
            !failure.mount.is_empty() && failure.mount != "unknown",
            "mount must be reported: {}",
            failure.mount
        );
        assert!(
            failure.capacity_blocks.contains("Available"),
            "block capacity must be reported: {}",
            failure.capacity_blocks
        );
        assert!(
            failure.capacity_inodes.contains("Inodes"),
            "inode capacity must be reported: {}",
            failure.capacity_inodes
        );
        let rendered = failure.to_string();
        assert!(rendered.contains("target=trae-session"), "{}", rendered);
        assert!(rendered.contains("mount=["), "{}", rendered);
        assert!(rendered.contains("capacity_blocks=["), "{}", rendered);
        assert!(rendered.contains("capacity_inodes=["), "{}", rendered);
        assert_eq!(leftover_probe_count(&slot), 0);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn healthy_targets_allow_launch_control() {
        let base = temp_test_dir("healthy");
        let slot = base.join("slot");
        let session = base.join("relay-session-state");
        let trae_cli = base.join("trae").join("cli");
        fs::create_dir_all(&slot).unwrap();
        let targets = write_targets(
            "traex",
            slot.to_str().unwrap(),
            session.to_str().unwrap(),
            Some(&trae_cli),
        );
        let marker = base.join("launched.marker");
        let mut probe = probe_target as fn(&WriteTarget) -> io::Result<()>;
        if let Err(failure) = run_preflight(&targets, &mut probe) {
            panic!("healthy preflight failed: {}", failure);
        }
        let status = Command::new("sh")
            .arg("-c")
            .arg("printf launched > \"$1\"")
            .arg("sh")
            .arg(&marker)
            .status()
            .expect("healthy launch control spawn");
        assert!(status.success());
        assert_eq!(fs::read_to_string(&marker).unwrap(), "launched");
        assert!(trae_cli.join("sessions").is_dir());
        assert_eq!(leftover_probe_count(&slot), 0);
        assert_eq!(leftover_probe_count(&session), 0);
        assert_eq!(leftover_probe_count(&trae_cli), 0);
        assert_eq!(leftover_probe_count(&trae_cli.join("sessions")), 0);
        let _ = fs::remove_dir_all(&base);
    }
}
