// Per-task git worktree lifecycle and repository sync for relay-loop.
//
// When `worktree_repo` is configured, every thread runs in its own git
// worktree (`task-<thread_root>`):
//   - Before creating/reusing a worktree, best-effort `git fetch` aligns the
//     base ref with origin so tasks never start from stale commits.
//   - Follow-up turns in the same thread reuse the retained worktree and
//     rebase clean commits onto the latest base ref.
//   - On finish, a clean worktree with no new commits is removed; a worktree
//     with commits is aligned (rebased) onto the latest base ref when clean
//     and retained with its disposition reported.
//   - `sync_repo_ff` keeps shared harness repos (like flowkit) fast-forwarded
//     when clean without ever touching uncommitted edits.
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// Memory-bounded Git config applied to every git invocation. `git worktree
/// add` spawns a child `git reset --hard` that inherits these `-c` settings,
/// bounding the packfile mmap and delta-base cache of a full checkout.
const GIT_MEMORY_CONFIG: [(&str, &str); 4] = [
    ("core.packedGitLimit", "64m"),
    ("core.packedGitWindowSize", "16m"),
    ("core.deltaBaseCacheLimit", "16m"),
    ("core.bigFileThreshold", "1m"),
];

fn git_command(dir: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir);
    for (key, value) in GIT_MEMORY_CONFIG {
        cmd.arg("-c").arg(format!("{}={}", key, value));
    }
    cmd.args(args);
    cmd
}

#[derive(Clone, Debug)]
pub struct TaskWorktree {
    pub repo: String,
    pub path: String,
    pub base_oid: String,
    pub turn_start_oid: String,
    pub target_ref: String,
    pub reused: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeDisposition {
    Removed,
    Retained {
        path: String,
        has_commits: bool,
        is_dirty: bool,
        branch: Option<String>,
        aligned: Option<String>,
    },
}

impl WorktreeDisposition {
    pub fn note(&self) -> String {
        match self {
            WorktreeDisposition::Removed => "worktree removed (clean)".to_string(),
            WorktreeDisposition::Retained { path, has_commits, is_dirty, branch, aligned } => {
                let mut parts: Vec<String> = Vec::new();
                match (*has_commits, *is_dirty) {
                    (true, true) => parts.push("commits+dirty".into()),
                    (true, false) => parts.push("commits".into()),
                    (false, true) => parts.push("dirty".into()),
                    (false, false) => parts.push("retained".into()),
                }
                if let Some(b) = branch { parts.push(format!("branch {}", b)); }
                if let Some(a) = aligned { parts.push(a.clone()); }
                format!("worktree retained ({}): {}", parts.join(", "), path)
            }
        }
    }
}

fn git_output(dir: &str, args: &[&str]) -> Result<String, String> {
    let out = git_command(dir, args)
        .output()
        .map_err(|e| format!("git {:?} spawn failed: {}", args, e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git -C {} {:?} failed: {}", dir, args, stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn has_origin(repo: &str) -> bool {
    git_output(repo, &["remote", "get-url", "origin"]).is_ok()
}

fn try_fetch_origin(repo: &str) {
    if has_origin(repo) {
        let _ = git_output(repo, &["fetch", "--prune", "origin"]);
    }
}

fn is_clean(dir: &str) -> bool {
    git_output(dir, &["status", "--porcelain"])
        .map(|s| s.trim().is_empty())
        .unwrap_or(false)
}

fn resolve_target_ref(repo: &str, base_ref: &str) -> (String, Result<String, String>) {
    let explicit = base_ref.trim();
    if !explicit.is_empty() {
        if let Ok(oid) = git_output(repo, &["rev-parse", "--verify", explicit]) {
            let oid = oid.trim().to_string();
            if !oid.is_empty() {
                return (explicit.to_string(), Ok(oid));
            }
        }
    }
    if let Ok(up) = git_output(repo, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]) {
        let up = up.trim().to_string();
        if !up.is_empty() {
            if let Ok(oid) = git_output(repo, &["rev-parse", "--verify", &up]) {
                let oid = oid.trim().to_string();
                if !oid.is_empty() {
                    return (up, Ok(oid));
                }
            }
        }
    }
    let oid = git_output(repo, &["rev-parse", "--verify", "HEAD"]).map(|s| s.trim().to_string());
    ("HEAD".to_string(), oid)
}

/// Safely sync a shared repository (e.g. flowkit) with its origin upstream:
/// fetches origin, and fast-forwards ONLY when the working tree and index are
/// completely clean (never stashing or touching uncommitted edits).
pub fn sync_repo_ff(repo: &str) -> Result<String, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("repo path is empty".to_string());
    }
    try_fetch_origin(repo);
    if git_output(repo, &["rev-parse", "--verify", "@{u}"]).is_err() {
        return Ok(format!("sync {}: fetched (no upstream branch)", repo));
    }
    let head = git_output(repo, &["rev-parse", "--verify", "HEAD"])?.trim().to_string();
    let upstream = git_output(repo, &["rev-parse", "--verify", "@{u}"])?.trim().to_string();
    // Fast path: when the local branch already contains the upstream tip there
    // is nothing to merge, so skip the full `git status --porcelain` scan that
    // an always-dirty shared repo (e.g. flowkit) would otherwise pay per task.
    if head == upstream
        || git_output(repo, &["merge-base", "--is-ancestor", &upstream, "HEAD"]).is_ok()
    {
        return Ok(format!("sync {}: fetched (up to date)", repo));
    }
    if !is_clean(repo) {
        return Ok(format!("sync {}: fetched (dirty tree, skipped ff-merge)", repo));
    }
    git_output(repo, &["merge", "--ff-only", "@{u}"])?;
    let head = git_output(repo, &["rev-parse", "--short", "HEAD"])?.trim().to_string();
    Ok(format!("sync {}: ff-merged to {}", repo, head))
}

/// Ensure an untracked symlink name is listed in git's local `info/exclude`
/// so shared infra symlinks never dirty `git status` or trigger worktree retention.
#[cfg(unix)]
fn ensure_git_exclude(wt_path: &str, entry: &str) {
    let Ok(exc_path) = git_output(wt_path, &["rev-parse", "--git-path", "info/exclude"]) else {
        return;
    };
    let exc_p = Path::new(wt_path).join(exc_path.trim());
    let existing = fs::read_to_string(&exc_p).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == entry) {
        return;
    }
    if let Some(parent) = exc_p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(entry);
    updated.push('\n');
    let _ = fs::write(&exc_p, updated);
}

/// Symlink shared non-tracked infrastructure from the base repo into every
/// isolated task/slot worktree so shared venvs, builds, bins, repos, and tool
/// caches are globally available without per-worktree duplication.
#[cfg(unix)]
fn link_shared_infra(repo: &str, wt_path: &str) {
    let repo_p = Path::new(repo);
    let wt_p = Path::new(wt_path);

    let tmp_shared = ["venvs", "build", "bin", "repos", "harness", "nmem"];
    let dst_tmp = wt_p.join(".tmp");
    for name in tmp_shared {
        let src = repo_p.join(".tmp").join(name);
        if !src.is_dir() {
            continue;
        }
        let dst = dst_tmp.join(name);
        if dst.exists() || fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        if fs::create_dir_all(&dst_tmp).is_ok() {
            if std::os::unix::fs::symlink(&src, &dst).is_ok() {
                ensure_git_exclude(wt_path, ".tmp");
            }
        }
    }

    let dot_shared = [".baton", ".cache", ".codebase", ".meegle", ".pip", ".pi", ".trae"];
    for name in dot_shared {
        let src = repo_p.join(name);
        if !src.is_dir() {
            continue;
        }
        let dst = wt_p.join(name);
        if dst.exists() || fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        if std::os::unix::fs::symlink(&src, &dst).is_ok() {
            ensure_git_exclude(wt_path, name);
        }
    }
}

/// Query filesystem used percentage (0..=100) for `path` via `df -P`.
pub fn disk_usage_pct(path: &str) -> Option<u8> {
    let out = Command::new("df").args(["-P", path]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    for tok in line.split_whitespace() {
        if let Some(pct) = tok.strip_suffix('%') {
            if let Ok(v) = pct.parse::<u8>() {
                return Some(v.min(100));
            }
        }
    }
    None
}

/// Remove heavy ignored build/test/scratch artifacts inside a clean worktree
/// without ever following symlinks into shared infra (`venvs`, `build`, `repos`, etc.).
pub fn scrub_ignored_artifacts(wt_path: &str) {
    let wt = Path::new(wt_path);
    if !wt.is_dir() {
        return;
    }
    const HEAVY_DIRS: &[&str] = &[
        "target",
        "build",
        "bazel-out",
        "bazel-bin",
        "bazel-testlogs",
        ".pytest_cache",
        "__pycache__",
        ".mypy_cache",
    ];
    for name in HEAVY_DIRS {
        let p = wt.join(name);
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if !meta.file_type().is_symlink() && meta.is_dir() {
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
    // Inside `.tmp/`, preserve shared infra symlinks (venvs/build/bin/repos/harness/nmem)
    // and remove any non-symlink scratch files/directories left behind by earlier tasks.
    let tmp = wt.join(".tmp");
    if let Ok(tmeta) = fs::symlink_metadata(&tmp) {
        if !tmeta.file_type().is_symlink() && tmeta.is_dir() {
            if let Ok(rd) = fs::read_dir(&tmp) {
                for entry in rd.flatten() {
                    let ep = entry.path();
                    if let Ok(emeta) = fs::symlink_metadata(&ep) {
                        if emeta.file_type().is_symlink() {
                            continue;
                        }
                        if emeta.is_dir() {
                            let _ = fs::remove_dir_all(&ep);
                        } else {
                            let _ = fs::remove_file(&ep);
                        }
                    }
                }
            }
        }
    }
}

fn is_slot_pool_path(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.starts_with("slot-"))
        .unwrap_or(false)
}

/// Pick a unique sibling path for a warm-pool worktree that still holds work.
fn unique_retained_path(src: &Path) -> PathBuf {
    let parent = src.parent().unwrap_or_else(|| Path::new("."));
    let name = src.file_name().and_then(|n| n.to_str()).unwrap_or("worktree");
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut candidate = parent.join(format!("retained-{}-{}", name, stamp));
    let mut seq = 1u32;
    while candidate.exists() || fs::symlink_metadata(&candidate).is_ok() {
        candidate = parent.join(format!("retained-{}-{}-{}", name, stamp, seq));
        seq += 1;
    }
    candidate
}

/// Move a dirty or committed `slot-N` worktree aside in place so its work is
/// preserved at a unique retained path and `slot-N` returns to a clean pool.
fn quarantine_slot(repo: &str, slot_path: &Path) -> Result<String, String> {
    let dst_path = unique_retained_path(slot_path);
    let src = slot_path.to_string_lossy().to_string();
    let dst = dst_path.to_string_lossy().to_string();
    git_output(repo, &["worktree", "move", &src, &dst])?;
    Ok(dst)
}

/// Create an isolated `task-<thread_root>` worktree for callers that cannot
/// use the warm slot pool.
fn create_task_worktree(repo: &str, task_path: &Path, base_oid: &str, target_ref: String) -> Result<TaskWorktree, String> {
    let _ = git_output(repo, &["worktree", "prune"]);
    let task_str = task_path.to_string_lossy().to_string();
    git_output(repo, &["worktree", "add", "--detach", &task_str, base_oid])?;
    link_shared_infra(repo, &task_str);
    Ok(TaskWorktree {
        repo: repo.to_string(),
        path: task_str,
        base_oid: base_oid.to_string(),
        turn_start_oid: base_oid.to_string(),
        target_ref,
        reused: false,
    })
}

/// Compare two repository paths after trimming trailing slashes and resolving
/// symlinks, so `sync_repos` and `worktree_repo` agree on the same checkout.
pub fn repos_match(left: &str, right: &str) -> bool {
    let left = left.trim();
    let right = right.trim();
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left.trim_end_matches('/') == right.trim_end_matches('/') {
        return true;
    }
    let normalize = |raw: &str| -> PathBuf {
        let trimmed = raw.trim_end_matches('/');
        fs::canonicalize(trimmed).unwrap_or_else(|_| PathBuf::from(trimmed))
    };
    normalize(left) == normalize(right)
}

/// Reclaim stale `task-<tid>` worktrees older than `max_age_secs` that are not
/// in `active_threads`, then run `git worktree prune`.
pub fn gc_stale_worktrees(
    repo: &str,
    root: &str,
    active_threads: &HashSet<i64>,
    max_age_secs: u64,
) -> usize {
    let root_p = Path::new(root);
    if !root_p.is_dir() {
        return 0;
    }
    let now = SystemTime::now();
    let max_age = Duration::from_secs(max_age_secs);
    let mut removed = 0usize;
    if let Ok(rd) = fs::read_dir(root_p) {
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            let Some(tid_str) = name.strip_prefix("task-") else { continue };
            let Ok(tid) = tid_str.parse::<i64>() else { continue };
            if active_threads.contains(&tid) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            let age = meta.modified().ok().and_then(|m| now.duration_since(m).ok());
            if age.map(|a| a >= max_age).unwrap_or(false) {
                let pstr = path.to_string_lossy().to_string();
                let _ = git_output(repo, &["worktree", "remove", "--force", &pstr]);
                if path.exists() {
                    let _ = fs::remove_dir_all(&path);
                }
                if !path.exists() {
                    removed += 1;
                }
            }
        }
    }
    if removed > 0 && !repo.trim().is_empty() {
        let _ = git_output(repo, &["worktree", "prune"]);
    }
    removed
}

/// Reclaim stale top-level scratch directories inside an agent's `workdir`
/// (e.g. `/var/lib/relay-agents/work/e2e/cf-target`) older than `max_age_secs`,
/// never touching `tasks`, `.git`, `.tmp`, or symlinks.
pub fn gc_stale_workdir_scratch(workdir: &str, max_age_secs: u64) -> usize {
    let wd = Path::new(workdir);
    if !wd.is_dir() {
        return 0;
    }
    let now = SystemTime::now();
    let max_age = Duration::from_secs(max_age_secs);
    let mut removed = 0usize;
    if let Ok(rd) = fs::read_dir(wd) {
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if name == "tasks" || name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            let age = meta.modified().ok().and_then(|m| now.duration_since(m).ok());
            if age.map(|a| a >= max_age).unwrap_or(false) {
                if fs::remove_dir_all(&path).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

#[cfg(not(unix))]
fn link_shared_infra(_repo: &str, _wt_path: &str) {}

/// Fetches origin first so new worktrees start aligned with the latest base ref,
/// and rebases clean reused worktrees onto the latest base ref.
pub fn prepare(repo: &str, base_ref: &str, root: &str, thread_root: i64) -> Result<TaskWorktree, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("worktree_repo is empty".to_string());
    }
    try_fetch_origin(repo);
    let (target_ref, base_res) = resolve_target_ref(repo, base_ref);
    let base_oid = base_res?;
    if base_oid.is_empty() {
        return Err(format!("could not resolve base ref '{}' in {}", target_ref, repo));
    }
    fs::create_dir_all(root).map_err(|e| format!("create worktree root {}: {}", root, e))?;
    let abs_root = fs::canonicalize(root)
        .map_err(|e| format!("canonicalize worktree root {}: {}", root, e))?;

    let wt_path: PathBuf = abs_root.join(format!("task-{}", thread_root));
    let wt_str = wt_path.to_string_lossy().to_string();

    // Reuse an existing worktree for follow-up turns in the same thread.
    if wt_path.is_dir() && git_output(&wt_str, &["rev-parse", "--is-inside-work-tree"]).is_ok() {
        if is_clean(&wt_str) {
            if git_output(&wt_str, &["rebase", &base_oid]).is_err() {
                let _ = git_output(&wt_str, &["rebase", "--abort"]);
            }
        }
        let turn_start_oid = git_output(&wt_str, &["rev-parse", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| base_oid.clone());
        return Ok(TaskWorktree {
            repo: repo.to_string(),
            path: wt_str,
            base_oid,
            turn_start_oid,
            target_ref,
            reused: true,
        });
    }

    let _ = git_output(repo, &["worktree", "prune"]);
    git_output(repo, &["worktree", "add", "--detach", &wt_str, &base_oid])?;
    Ok(TaskWorktree {
        repo: repo.to_string(),
        path: wt_str,
        turn_start_oid: base_oid.clone(),
        base_oid,
        target_ref,
        reused: false,
    })
}

/// Fast path for concurrent slots: reuse a warm `slot-<slot>` worktree via
/// `git checkout --detach <base_oid> && git clean -fd` instead of checking out
/// 15k+ files from scratch on every task. A dirty or committed slot is moved
/// to a unique retained path (preserving its work) and replaced with a fresh
/// clean slot; callers that already fetched origin use
/// `prepare_for_slot_after_fetch` to avoid a duplicate fetch per task.
pub fn prepare_for_slot(repo: &str, base_ref: &str, root: &str, thread_root: i64, slot: u32) -> Result<TaskWorktree, String> {
    prepare_for_slot_inner(repo, base_ref, root, thread_root, slot, true)
}

/// Same as `prepare_for_slot` when the caller's `sync_repo_ff` already fetched
/// origin for this repository in the current task.
pub fn prepare_for_slot_after_fetch(repo: &str, base_ref: &str, root: &str, thread_root: i64, slot: u32) -> Result<TaskWorktree, String> {
    prepare_for_slot_inner(repo, base_ref, root, thread_root, slot, false)
}

fn prepare_for_slot_inner(repo: &str, base_ref: &str, root: &str, thread_root: i64, slot: u32, fetch_origin: bool) -> Result<TaskWorktree, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("worktree_repo is empty".to_string());
    }
    if fetch_origin {
        try_fetch_origin(repo);
    }
    let (target_ref, base_res) = resolve_target_ref(repo, base_ref);
    let base_oid = base_res?;
    if base_oid.is_empty() {
        return Err(format!("could not resolve base ref '{}' in {}", target_ref, repo));
    }
    fs::create_dir_all(root).map_err(|e| format!("create worktree root {}: {}", root, e))?;
    let abs_root = fs::canonicalize(root)
        .map_err(|e| format!("canonicalize worktree root {}: {}", root, e))?;

    // Preserve thread-specific worktree if one already exists (e.g. follow-up with commits).
    let task_path = abs_root.join(format!("task-{}", thread_root));
    if task_path.is_dir() && git_output(&task_path.to_string_lossy(), &["rev-parse", "--is-inside-work-tree"]).is_ok() {
        let task_str = task_path.to_string_lossy().to_string();
        if is_clean(&task_str) {
            if git_output(&task_str, &["rebase", &base_oid]).is_err() {
                let _ = git_output(&task_str, &["rebase", "--abort"]);
            }
        }
        link_shared_infra(repo, &task_str);
        let turn_start_oid = git_output(&task_str, &["rev-parse", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| base_oid.clone());
        return Ok(TaskWorktree {
            repo: repo.to_string(),
            path: task_str,
            base_oid,
            turn_start_oid,
            target_ref,
            reused: true,
        });
    }

    let slot_path = abs_root.join(format!("slot-{}", slot));
    let slot_str = slot_path.to_string_lossy().to_string();
    if slot_path.is_dir() && git_output(&slot_str, &["rev-parse", "--is-inside-work-tree"]).is_ok() {
        if is_clean(&slot_str) {
            if git_output(&slot_str, &["checkout", "--detach", "--force", &base_oid]).is_ok() {
                let _ = git_output(&slot_str, &["clean", "-fd"]);
                scrub_ignored_artifacts(&slot_str);
                link_shared_infra(repo, &slot_str);
                return Ok(TaskWorktree {
                    repo: repo.to_string(),
                    path: slot_str,
                    turn_start_oid: base_oid.clone(),
                    base_oid,
                    target_ref,
                    reused: true,
                });
            }
            return create_task_worktree(repo, &task_path, &base_oid, target_ref);
        }
        // Dirty/committed warm slot: preserve its work at a unique retained
        // path and fall through to create a clean `slot-N` instead of leaving
        // the pool poisoned and forcing full `worktree add` checkouts.
        if quarantine_slot(repo, &slot_path).is_err() {
            return create_task_worktree(repo, &task_path, &base_oid, target_ref);
        }
    }

    // If `slot_path` still exists on disk as an orphaned non-worktree directory
    // (e.g. a leftover `build64_release/` without `.git`), clear it before
    // `git worktree add` so the slot never enters an infinite claim/release loop.
    if slot_path.exists() {
        let _ = fs::remove_dir_all(&slot_path);
    }
    let _ = git_output(repo, &["worktree", "prune"]);
    git_output(repo, &["worktree", "add", "--detach", &slot_str, &base_oid])?;
    link_shared_infra(repo, &slot_str);
    Ok(TaskWorktree {
        repo: repo.to_string(),
        path: slot_str,
        turn_start_oid: base_oid.clone(),
        base_oid,
        target_ref,
        reused: false,
    })
}

/// Inspect a thread worktree after the runner exits:
/// - clean with no new commits -> remove & prune
/// - committed & clean -> fetch + rebase onto latest base ref so changes stay aligned
/// - dirty or committed -> retain so no work is ever lost
pub fn finalize(wt: &TaskWorktree) -> Result<WorktreeDisposition, String> {
    if !Path::new(&wt.path).exists() {
        let _ = git_output(&wt.repo, &["worktree", "prune"]);
        return Ok(WorktreeDisposition::Removed);
    }
    let head_oid = git_output(&wt.path, &["rev-parse", "HEAD"])?.trim().to_string();
    let has_commits = head_oid != wt.base_oid;
    let is_dirty = !is_clean(&wt.path);
    let branch = git_output(&wt.path, &["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let is_slot_pool = is_slot_pool_path(&wt.path);

    if !has_commits && !is_dirty {
        if is_slot_pool {
            // Keep warm slot worktree on disk so the next task reuses it in <1s,
            // while scrubbing heavy ignored build/scratch dirs so slots never bloat.
            scrub_ignored_artifacts(&wt.path);
            return Ok(WorktreeDisposition::Removed);
        }
        if git_output(&wt.repo, &["worktree", "remove", &wt.path]).is_err() {
            git_output(&wt.repo, &["worktree", "remove", "--force", &wt.path])?;
        }
        let _ = git_output(&wt.repo, &["worktree", "prune"]);
        return Ok(WorktreeDisposition::Removed);
    }

    // A dirty or committed warm-pool slot is quarantined to a unique retained
    // path so its work is never lost and `slot-N` can be reused cleanly.
    let mut retained_path = wt.path.clone();
    if is_slot_pool {
        if let Ok(dst) = quarantine_slot(&wt.repo, Path::new(&wt.path)) {
            retained_path = dst;
        }
    }

    let mut aligned: Option<String> = None;
    if retained_path == wt.path && has_commits && !is_dirty {
        try_fetch_origin(&wt.repo);
        let (_, latest_res) = resolve_target_ref(&wt.repo, &wt.target_ref);
        if let Ok(latest_oid) = latest_res {
            if !latest_oid.is_empty() && latest_oid != wt.base_oid {
                match git_output(&wt.path, &["rebase", &latest_oid]) {
                    Ok(_) => aligned = Some(format!("aligned {}", &latest_oid[..latest_oid.len().min(8)])),
                    Err(_) => {
                        let _ = git_output(&wt.path, &["rebase", "--abort"]);
                        aligned = Some("rebase conflict".to_string());
                    }
                }
            }
        }
    }

    Ok(WorktreeDisposition::Retained {
        path: retained_path,
        has_commits,
        is_dirty,
        branch,
        aligned,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile {
    pub path: String,
    pub adds: u32,
    pub dels: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSummary {
    pub files: Vec<DiffFile>,
    pub adds: u32,
    pub dels: u32,
    pub patch: String,
    pub truncated: bool,
    /// SHA-256 of the full (untruncated) patch, used to dedupe review requests
    /// for an unchanged diff.
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocAttachment {
    pub path: String,
    pub content: String,
    pub truncated: bool,
}

/// Extract unique relative `.md` file paths referenced in report narrative text.
pub fn extract_md_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | ')' | '[' | ']' | ',' | ';' | '<' | '>')
    }) {
        let p = raw.trim().trim_start_matches("./");
        if p.is_empty() || !p.ends_with(".md") || p.starts_with('/') || p.contains("..") {
            continue;
        }
        if !p.contains('/') && !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
            continue;
        }
        if !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.')) {
            continue;
        }
        if seen.insert(p.to_string()) {
            out.push(p.to_string());
        }
    }
    out
}

/// Collect real Markdown document contents referenced in the narrative or changed
/// by the task diff, strictly bounded to files inside `wt.path` (or `wt.repo`).
pub fn collect_docs(
    wt: &TaskWorktree,
    narrative: &str,
    diff_files: &[DiffFile],
    max_docs: usize,
    max_per_doc: usize,
    max_total: usize,
) -> Vec<DocAttachment> {
    let mut candidates = extract_md_paths(narrative);
    for f in diff_files {
        let p = f.path.trim().trim_start_matches("./");
        if p.ends_with(".md") && !p.starts_with('/') && !p.contains("..") && !candidates.iter().any(|c| c == p) {
            candidates.push(p.to_string());
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for r in [&wt.path, &wt.repo] {
        if let Ok(canon) = Path::new(r).canonicalize() {
            if !roots.iter().any(|x| x == &canon) {
                roots.push(canon);
            }
        }
    }
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for rel in candidates {
        if out.len() >= max_docs || total_bytes >= max_total {
            break;
        }
        let mut found: Option<String> = None;
        for root in &roots {
            let candidate = root.join(&rel);
            let Ok(canon) = candidate.canonicalize() else { continue };
            if !canon.starts_with(root) || !canon.is_file() {
                continue;
            }
            if let Ok(bytes) = fs::read(&canon) {
                if bytes.contains(&0) {
                    continue;
                }
                if let Ok(s) = String::from_utf8(bytes) {
                    found = Some(s);
                    break;
                }
            }
        }
        let Some(raw) = found else { continue };
        let budget = max_per_doc.min(max_total.saturating_sub(total_bytes));
        if budget == 0 {
            break;
        }
        let (content, truncated) = if raw.len() > budget {
            let mut end = budget;
            while end > 0 && !raw.is_char_boundary(end) {
                end -= 1;
            }
            if let Some(nl) = raw[..end].rfind('\n') {
                end = nl;
            }
            (raw[..end].to_string(), true)
        } else {
            (raw, false)
        };
        total_bytes += content.len();
        out.push(DocAttachment { path: rel, content, truncated });
    }
    out
}

/// Resolve the cleanest diff anchor for a task worktree:
/// 1. If `HEAD` is already reachable from any `refs/remotes/origin/*` ref (e.g.,
///    the agent checked out or merged+pushed an existing remote branch like
///    `origin/velox_stream`), anchor to `"HEAD"` so hundreds of historical
///    branch files are never swept into `collect_diff()` or `run_post_lint()`.
/// 2. If `turn_start_oid` is an ancestor of `HEAD` (normal single-turn work or
///    reused worktree with new local commits), anchor to `turn_start_oid`.
/// 3. If the current branch has an upstream `@{u}` (e.g. a feature branch with
///    local commits), anchor to `merge-base(@{u}, HEAD)`.
/// 4. Otherwise fall back to `merge-base(target_ref, HEAD)` / `base_oid`.
fn diff_anchor(wt: &TaskWorktree) -> String {
    let head_oid = git_output(&wt.path, &["rev-parse", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !head_oid.is_empty() && head_oid != wt.turn_start_oid.trim() {
        if let Ok(refs) = git_output(&wt.path, &["for-each-ref", "--contains", "HEAD", "refs/remotes/origin"]) {
            if !refs.trim().is_empty() {
                return "HEAD".to_string();
            }
        }
    }
    let start = wt.turn_start_oid.trim();
    if !start.is_empty()
        && git_output(&wt.path, &["merge-base", "--is-ancestor", start, "HEAD"]).is_ok()
    {
        return start.to_string();
    }
    if git_output(&wt.path, &["rev-parse", "--verify", "-q", "@{u}"]).is_ok() {
        if let Ok(mb) = git_output(&wt.path, &["merge-base", "@{u}", "HEAD"]) {
            let s = mb.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    let tref = wt.target_ref.trim();
    if !tref.is_empty() && tref != "HEAD" {
        if let Ok(mb) = git_output(&wt.path, &["merge-base", tref, "HEAD"]) {
            let s = mb.trim();
            if !s.is_empty() { return s.to_string(); }
        }
    }
    if let Ok(mb) = git_output(&wt.path, &["merge-base", &wt.base_oid, "HEAD"]) {
        let s = mb.trim();
        if !s.is_empty() { return s.to_string(); }
    }
    wt.base_oid.clone()
}

/// Capture `git diff <anchor>` (covers committed AND uncommitted changes in the
/// task worktree) as per-file line stats plus a bounded unified diff patch.
pub fn collect_diff(wt: &TaskWorktree, max_bytes: usize) -> Option<DiffSummary> {
    if !Path::new(&wt.path).exists() || wt.base_oid.trim().is_empty() {
        return None;
    }
    let anchor = diff_anchor(wt);
    let numstat = git_output(&wt.path, &["diff", "--numstat", &anchor]).ok()?;
    let mut files: Vec<DiffFile> = Vec::new();
    let mut total_adds: u32 = 0;
    let mut total_dels: u32 = 0;
    for line in numstat.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(a), Some(d), Some(p)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let path = p.trim();
        if path.is_empty() { continue; }
        let adds = a.parse::<u32>().unwrap_or(0);
        let dels = d.parse::<u32>().unwrap_or(0);
        total_adds = total_adds.saturating_add(adds);
        total_dels = total_dels.saturating_add(dels);
        files.push(DiffFile { path: path.to_string(), adds, dels });
    }
    if files.is_empty() {
        return None;
    }
    let raw_patch = git_output(&wt.path, &["diff", "--no-color", "-U3", &anchor]).unwrap_or_default();
    let hash = crate::sha256::hex(raw_patch.as_bytes());
    let (patch, truncated) = if raw_patch.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !raw_patch.is_char_boundary(end) { end -= 1; }
        // Prefer cutting cleanly at a newline.
        if let Some(nl) = raw_patch[..end].rfind('\n') { end = nl; }
        (raw_patch[..end].to_string(), true)
    } else {
        (raw_patch, false)
    };
    Some(DiffSummary { files, adds: total_adds, dels: total_dels, patch, truncated, hash })
}

/// Run deterministic applet gates (`code-lint`, `md-lint`, and `mr-lint` when
/// the task carries an MR narrative on a feature branch) on files committed in
/// a task worktree relative to `wt.base_oid`. Returns concise `lint: ...` notes
/// for `report_json.notes`. Skips tools not present in PATH or when no matching
/// files changed.
pub fn run_post_lint(wt: &TaskWorktree) -> Vec<String> {
    let mut notes = Vec::new();
    let anchor = diff_anchor(wt);
    let Ok(diff) = git_output(&wt.path, &["diff", "--name-only", &format!("{}..HEAD", anchor)]) else {
        return notes;
    };
    let mut md_files: Vec<String> = Vec::new();
    let mut code_files: Vec<String> = Vec::new();
    for line in diff.lines().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        if !Path::new(&wt.path).join(line).is_file() {
            continue;
        }
        if line.ends_with(".md") {
            md_files.push(line.to_string());
        } else if matches!(
            Path::new(line).extension().and_then(|e| e.to_str()),
            Some("c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "rs" | "py" | "ts" | "js" | "go" | "sh")
        ) {
            code_files.push(line.to_string());
        }
    }
    if !md_files.is_empty() {
        if let Some(note) = run_linter(&wt.path, "md-lint", &md_files) {
            notes.push(note);
        }
    }
    if !code_files.is_empty() {
        if let Some(note) = run_linter(&wt.path, "code-lint", &code_files) {
            notes.push(note);
        }
    }
    if let Some(note) = run_mr_lint(&wt.path) {
        notes.push(note);
    }
    notes
}

/// Run `mr-lint check --file <mr-body> --branch <branch>` when the task
/// worktree carries an MR narrative (`.tmp/mr-body.md` or `mr-body.md`) and a
/// feature branch. Detached HEAD or base-branch worktrees have no MR identity
/// yet, so they skip instead of failing the branch-name gate on `HEAD`/`main`.
fn run_mr_lint(dir: &str) -> Option<String> {
    let branch = git_output(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).ok()?.trim().to_string();
    if branch.is_empty() || matches!(branch.as_str(), "main" | "master") {
        return None;
    }
    let body = [".tmp/mr-body.md", "mr-body.md"]
        .into_iter()
        .find(|rel| Path::new(dir).join(rel).is_file())?;
    match lint_invocation(dir, "mr-lint", &["check", "--file", body, "--branch", branch.as_str()]) {
        LintOutcome::Missing => None,
        LintOutcome::Ok => Some("lint: mr-lint ok (1 file)".to_string()),
        LintOutcome::Fail(brief) => Some(format!("lint: mr-lint fail ({})", brief)),
    }
}

fn run_linter(dir: &str, bin: &str, files: &[String]) -> Option<String> {
    // md-lint takes positional paths; code-lint accepts exactly one `--file` per
    // process (`--file` cannot be repeated), so every file gets its own run.
    if bin == "code-lint" {
        let mut ok = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for f in files {
            match lint_invocation(dir, bin, &["check", "--file", f.as_str()]) {
                LintOutcome::Missing => return None,
                LintOutcome::Ok => ok += 1,
                LintOutcome::Fail(brief) => failures.push(format!("{}: {}", f, brief)),
            }
        }
        if ok + failures.len() == 0 { return None; }
        return Some(if failures.is_empty() {
            format!("lint: {} ok ({} file{})", bin, ok, if ok == 1 { "" } else { "s" })
        } else {
            format!("lint: {} fail ({}/{} files · {})", bin, failures.len(), ok + failures.len(), failures[0])
        });
    }
    let mut args: Vec<&str> = vec!["check"];
    args.extend(files.iter().map(|f| f.as_str()));
    match lint_invocation(dir, bin, &args) {
        LintOutcome::Missing => None,
        LintOutcome::Ok => Some(format!("lint: {} ok ({} file{})", bin, files.len(), if files.len() == 1 { "" } else { "s" })),
        LintOutcome::Fail(brief) => Some(format!("lint: {} fail ({})", bin, brief)),
    }
}

enum LintOutcome {
    Missing,
    Ok,
    Fail(String),
}

fn lint_invocation(dir: &str, bin: &str, args: &[&str]) -> LintOutcome {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir).args(args);
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LintOutcome::Missing,
        Err(e) => return LintOutcome::Fail(format!("error ({})", e)),
    };
    if out.status.success() { return LintOutcome::Ok; }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    LintOutcome::Fail(lint_brief(&combined))
}

/// Linters print either plain text or a JSON schema; prefer the first finding's
/// `rule_id`/`message` and fall back to the first non-empty line.
fn lint_brief(output: &str) -> String {
    let rule = crate::runner::json_str_field(output, "rule_id");
    let message = crate::runner::json_str_field(output, "message");
    let text = match (rule, message) {
        (Some(r), Some(m)) => format!("{}: {}", r, m),
        (None, Some(m)) => m,
        _ => output
            .lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .unwrap_or("failed")
            .to_string(),
    };
    text.chars().take(140).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "relay-wt-test-{}-{}-{}",
            std::process::id(),
            n,
            label
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_repo(dir: &Path) {
        let d = dir.to_string_lossy().to_string();
        git_output(&d, &["init"]).unwrap();
        git_output(&d, &["config", "user.email", "test@example.com"]).unwrap();
        git_output(&d, &["config", "user.name", "Test User"]).unwrap();
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        git_output(&d, &["add", "README.md"]).unwrap();
        git_output(&d, &["commit", "-m", "init"]).unwrap();
    }

    #[test]
    fn clean_worktree_is_removed_and_absent_from_worktree_list() {
        let base = temp_dir("clean");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt = prepare(repo.to_str().unwrap(), "", root.to_str().unwrap(), 42).unwrap();
        assert!(!wt.reused);
        assert!(Path::new(&wt.path).is_dir());
        let list_before = git_output(repo.to_str().unwrap(), &["worktree", "list"]).unwrap();
        assert!(list_before.contains(&wt.path), "expected worktree in list: {}", list_before);

        let disp = finalize(&wt).unwrap();
        assert_eq!(disp, WorktreeDisposition::Removed);
        assert!(!Path::new(&wt.path).exists());
        let list_after = git_output(repo.to_str().unwrap(), &["worktree", "list"]).unwrap();
        assert!(!list_after.contains(&wt.path), "worktree should be pruned: {}", list_after);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn dirty_worktree_is_retained() {
        let base = temp_dir("dirty");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt = prepare(repo.to_str().unwrap(), "", root.to_str().unwrap(), 77).unwrap();
        fs::write(Path::new(&wt.path).join("wip.txt"), "uncommitted\n").unwrap();

        let disp = finalize(&wt).unwrap();
        assert_eq!(
            disp,
            WorktreeDisposition::Retained {
                path: wt.path.clone(),
                has_commits: false,
                is_dirty: true,
                branch: None,
                aligned: None,
            }
        );
        assert!(Path::new(&wt.path).join("wip.txt").is_file());
        assert!(disp.note().contains("dirty"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn committed_worktree_is_retained_with_branch_info() {
        let base = temp_dir("committed");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 88).unwrap();
        git_output(&wt.path, &["checkout", "-b", "fix-wal-reopen"]).unwrap();
        fs::write(Path::new(&wt.path).join("fix.txt"), "done\n").unwrap();
        git_output(&wt.path, &["add", "fix.txt"]).unwrap();
        git_output(&wt.path, &["commit", "-m", "fix wal"]).unwrap();

        let disp = finalize(&wt).unwrap();
        assert_eq!(
            disp,
            WorktreeDisposition::Retained {
                path: wt.path.clone(),
                has_commits: true,
                is_dirty: false,
                branch: Some("fix-wal-reopen".to_string()),
                aligned: None,
            }
        );
        assert!(Path::new(&wt.path).is_dir());
        assert!(disp.note().contains("commits, branch fix-wal-reopen"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn two_concurrent_worktrees_are_isolated() {
        let base = temp_dir("parallel");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt1 = prepare(repo.to_str().unwrap(), "", root.to_str().unwrap(), 101).unwrap();
        let wt2 = prepare(repo.to_str().unwrap(), "", root.to_str().unwrap(), 102).unwrap();
        assert_ne!(wt1.path, wt2.path);

        fs::write(Path::new(&wt1.path).join("README.md"), "slot-1-edit\n").unwrap();
        assert_eq!(fs::read_to_string(Path::new(&wt2.path).join("README.md")).unwrap(), "hello\n");
        assert_eq!(fs::read_to_string(repo.join("README.md")).unwrap(), "hello\n");

        let d2 = finalize(&wt2).unwrap();
        let d1 = finalize(&wt1).unwrap();
        assert_eq!(d2, WorktreeDisposition::Removed);
        assert!(matches!(d1, WorktreeDisposition::Retained { is_dirty: true, .. }));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn finalize_aligns_committed_worktree_and_reuses_for_thread_followup() {
        let base = temp_dir("align");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt1 = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 500).unwrap();
        fs::write(Path::new(&wt1.path).join("feat.txt"), "v1\n").unwrap();
        git_output(&wt1.path, &["add", "feat.txt"]).unwrap();
        git_output(&wt1.path, &["commit", "-m", "add feat"]).unwrap();

        // Meanwhile main advances with another file.
        fs::write(repo.join("main_update.txt"), "from-main\n").unwrap();
        git_output(repo.to_str().unwrap(), &["add", "main_update.txt"]).unwrap();
        git_output(repo.to_str().unwrap(), &["commit", "-m", "main update"]).unwrap();

        let disp = finalize(&wt1).unwrap();
        match disp {
            WorktreeDisposition::Retained { aligned: Some(ref a), .. } => {
                assert!(a.starts_with("aligned "), "expected aligned note: {}", a);
            }
            other => panic!("expected aligned retained worktree, got {:?}", other),
        }
        assert!(Path::new(&wt1.path).join("main_update.txt").is_file());
        assert!(Path::new(&wt1.path).join("feat.txt").is_file());

        // Turn 2 in the same thread reuses the exact worktree.
        let wt2 = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 500).unwrap();
        assert!(wt2.reused);
        assert_eq!(wt2.path, wt1.path);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_repo_ff_fast_forwards_clean_and_skips_dirty() {
        let base = temp_dir("sync");
        let origin = base.join("origin.git");
        let clone_a = base.join("clone_a");
        let clone_b = base.join("clone_b");
        fs::create_dir_all(&origin).unwrap();
        git_output(origin.to_str().unwrap(), &["init", "--bare"]).unwrap();
        git_output(base.to_str().unwrap(), &["clone", origin.to_str().unwrap(), clone_a.to_str().unwrap()]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["config", "user.email", "t@e.com"]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["config", "user.name", "T"]).unwrap();
        fs::write(clone_a.join("a.txt"), "1\n").unwrap();
        git_output(clone_a.to_str().unwrap(), &["add", "a.txt"]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["commit", "-m", "c1"]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["push", "-u", "origin", "HEAD"]).unwrap();

        git_output(base.to_str().unwrap(), &["clone", origin.to_str().unwrap(), clone_b.to_str().unwrap()]).unwrap();

        // Advance origin from clone_a.
        fs::write(clone_a.join("b.txt"), "2\n").unwrap();
        git_output(clone_a.to_str().unwrap(), &["add", "b.txt"]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["commit", "-m", "c2"]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["push"]).unwrap();

        // Clean clone_b fast-forwards cleanly.
        let msg = sync_repo_ff(clone_b.to_str().unwrap()).unwrap();
        assert!(msg.contains("ff-merged"), "{}", msg);
        assert!(clone_b.join("b.txt").is_file());

        // Up-to-date clone_b skips the status scan and reports up to date.
        let msg_same = sync_repo_ff(clone_b.to_str().unwrap()).unwrap();
        assert!(msg_same.contains("up to date"), "{}", msg_same);

        // Advance origin again, then a dirty clone_b skips ff-merge and preserves work.
        fs::write(clone_a.join("c.txt"), "3\n").unwrap();
        git_output(clone_a.to_str().unwrap(), &["add", "c.txt"]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["commit", "-m", "c3"]).unwrap();
        git_output(clone_a.to_str().unwrap(), &["push"]).unwrap();

        fs::write(clone_b.join("local.txt"), "wip\n").unwrap();
        let msg2 = sync_repo_ff(clone_b.to_str().unwrap()).unwrap();
        assert!(msg2.contains("dirty"), "{}", msg2);
        assert_eq!(fs::read_to_string(clone_b.join("local.txt")).unwrap(), "wip\n");
        assert!(!clone_b.join("c.txt").exists(), "dirty tree must not be merged");

        // Once cleaned, the same clone fast-forwards to the new upstream tip.
        fs::remove_file(clone_b.join("local.txt")).unwrap();
        let msg3 = sync_repo_ff(clone_b.to_str().unwrap()).unwrap();
        assert!(msg3.contains("ff-merged"), "{}", msg3);
        assert!(clone_b.join("c.txt").is_file());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn post_lint_reports_clean_or_skips_when_no_files_changed() {
        let base = temp_dir("postlint");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 901).unwrap();
        // No commits yet -> no lint notes.
        assert!(run_post_lint(&wt).is_empty());

        // Commit a markdown file; if md-lint is installed on host it runs and produces a lint: note.
        fs::write(Path::new(&wt.path).join("doc.md"), "# Title\n\nBody.\n").unwrap();
        git_output(&wt.path, &["add", "doc.md"]).unwrap();
        git_output(&wt.path, &["commit", "-m", "add doc"]).unwrap();
        let notes = run_post_lint(&wt);
        if Command::new("md-lint").arg("--version").output().is_ok() {
            assert!(notes.iter().any(|n| n.starts_with("lint: md-lint ")), "{:?}", notes);
        }

        // code-lint takes `--file` (positional paths are rejected), and `--file`
        // cannot repeat, so a regression in the arg style surfaces here as a
        // clap "unexpected argument" note instead of a real lint verdict.
        fs::write(Path::new(&wt.path).join("tool.py"), "def f():\n    return 1   \n").unwrap();
        git_output(&wt.path, &["add", "tool.py"]).unwrap();
        git_output(&wt.path, &["commit", "-m", "add tool"]).unwrap();
        let notes2 = run_post_lint(&wt);
        if Command::new("code-lint").arg("check").output().is_ok() {
            let note = notes2
                .iter()
                .find(|n| n.starts_with("lint: code-lint"))
                .unwrap_or_else(|| panic!("code-lint note missing: {:?}", notes2));
            assert!(!note.contains("unexpected argument"), "arg style regressed: {}", note);
            assert!(note.contains("whitespace.trailing"), "real finding expected: {}", note);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn collect_diff_hashes_full_patch_and_changes_with_edits() {
        let base = temp_dir("diffhash");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let wt = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 902).unwrap();
        fs::write(Path::new(&wt.path).join("a.txt"), "one\n").unwrap();
        git_output(&wt.path, &["add", "a.txt"]).unwrap();
        git_output(&wt.path, &["commit", "-m", "add a"]).unwrap();
        let d1 = collect_diff(&wt, 24 * 1024).unwrap();
        assert_eq!(d1.hash.len(), 64);
        assert!(d1.hash.chars().all(|c| c.is_ascii_hexdigit()));
        fs::write(Path::new(&wt.path).join("a.txt"), "two\n").unwrap();
        git_output(&wt.path, &["add", "a.txt"]).unwrap();
        git_output(&wt.path, &["commit", "-m", "edit a"]).unwrap();
        let d2 = collect_diff(&wt, 24 * 1024).unwrap();
        assert_ne!(d1.hash, d2.hash);
        let d2_short = collect_diff(&wt, 16).unwrap();
        assert!(d2_short.truncated);
        assert_eq!(d2.hash, d2_short.hash, "hash must cover the full patch even when the packet truncates");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn post_lint_runs_mr_lint_only_on_feature_branch_with_mr_body() {
        if Command::new("mr-lint").arg("--version").output().is_err() {
            return;
        }
        let base = temp_dir("mrlint");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let wt = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 903).unwrap();
        fs::write(Path::new(&wt.path).join("tool.py"), "def f():\n    return 1\n").unwrap();
        git_output(&wt.path, &["add", "tool.py"]).unwrap();
        git_output(&wt.path, &["commit", "-m", "add tool"]).unwrap();
        fs::create_dir_all(Path::new(&wt.path).join(".tmp")).unwrap();
        fs::write(Path::new(&wt.path).join(".tmp/mr-body.md"), "# body\n").unwrap();
        // Detached HEAD has no MR branch identity -> skip mr-lint.
        assert!(!run_post_lint(&wt).iter().any(|n| n.starts_with("lint: mr-lint")));
        git_output(&wt.path, &["checkout", "-b", "fix-review-packet"]).unwrap();
        let notes = run_post_lint(&wt);
        let note = notes
            .iter()
            .find(|n| n.starts_with("lint: mr-lint"))
            .unwrap_or_else(|| panic!("mr-lint note missing: {:?}", notes));
        assert!(note.contains(" fail "), "incomplete MR body must fail mr-lint: {}", note);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn invalid_repo_returns_error() {
        let base = temp_dir("invalid");
        let not_repo = base.join("plain");
        let root = base.join("tasks");
        fs::create_dir_all(&not_repo).unwrap();
        let err = prepare(not_repo.to_str().unwrap(), "", root.to_str().unwrap(), 9).unwrap_err();
        assert!(err.contains("failed"), "unexpected error: {}", err);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn collect_docs_reads_referenced_and_changed_md_and_blocks_traversal() {
        let base = temp_dir("collect-docs");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let outside = base.join("secret.md");
        fs::write(&outside, "# Secret\nshould never load\n").unwrap();

        let wt = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 42).unwrap();
        let doc_a = Path::new(&wt.path).join("docs/reports/a.md");
        let doc_b = Path::new(&wt.path).join("docs/b.md");
        fs::create_dir_all(doc_a.parent().unwrap()).unwrap();
        fs::write(&doc_a, "# Report A\n\nAll green.\n").unwrap();
        fs::write(&doc_b, "# Doc B\n\nChanged file.\n").unwrap();

        let narrative = "See `docs/reports/a.md` and `../secret.md` and `/etc/passwd.md`.";
        let diff_files = vec![DiffFile { path: "docs/b.md".to_string(), adds: 3, dels: 0 }];
        let docs = collect_docs(&wt, narrative, &diff_files, 8, 64 * 1024, 256 * 1024);
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0].path, "docs/reports/a.md");
        assert!(docs[0].content.contains("Report A"));
        assert!(!docs[0].truncated);
        assert_eq!(docs[1].path, "docs/b.md");
        assert!(docs[1].content.contains("Doc B"));

        // Per-doc truncation respects UTF-8 boundaries cleanly.
        let big = format!("# Big\n{}", "line of content\n".repeat(30));
        fs::write(&doc_a, &big).unwrap();
        let trunc = collect_docs(&wt, "`docs/reports/a.md`", &[], 1, 80, 200);
        assert_eq!(trunc.len(), 1);
        assert!(trunc[0].truncated);
        assert!(trunc[0].content.len() <= 80);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn link_shared_infra_symlinks_tmp_and_dot_dirs_into_worktree() {
        let base = temp_dir("shared-infra");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        fs::write(repo.join(".gitignore"), ".tmp/\n.baton/\n.cache/\n.pi/\n").unwrap();
        git_output(repo.to_str().unwrap(), &["add", ".gitignore"]).unwrap();
        git_output(repo.to_str().unwrap(), &["commit", "-m", "ignore infra"]).unwrap();

        for rel in [".tmp/venvs", ".tmp/build", ".tmp/bin", ".tmp/repos", ".tmp/harness", ".baton", ".cache", ".pi"] {
            fs::create_dir_all(repo.join(rel)).unwrap();
        }

        let wt = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 77, 0).unwrap();
        for rel in [".tmp/venvs", ".tmp/build", ".tmp/bin", ".tmp/repos", ".tmp/harness", ".baton", ".cache", ".pi"] {
            let p = Path::new(&wt.path).join(rel);
            assert!(fs::symlink_metadata(&p).map(|m| m.file_type().is_symlink()).unwrap_or(false), "expected symlink at {}", p.display());
        }
        assert!(is_clean(&wt.path), "shared infra symlinks must keep git worktree clean");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reused_diverged_worktree_scopes_diff_and_lint_to_current_turn_only() {
        let base = temp_dir("reused-diverged");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        // Turn 1: create task worktree with an earlier commit on a feature branch.
        let wt1 = prepare(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 777).unwrap();
        git_output(&wt1.path, &["checkout", "-b", "feat-diverged"]).unwrap();
        fs::write(Path::new(&wt1.path).join("legacy.md"), "# Legacy\nold branch content\n").unwrap();
        git_output(&wt1.path, &["add", "legacy.md"]).unwrap();
        git_output(&wt1.path, &["commit", "-m", "earlier branch commit"]).unwrap();

        // Base repo advances on main with a different commit so branches diverge.
        fs::write(repo.join("main_only.txt"), "main\n").unwrap();
        git_output(repo.to_str().unwrap(), &["add", "main_only.txt"]).unwrap();
        git_output(repo.to_str().unwrap(), &["commit", "-m", "main advance"]).unwrap();

        // Turn 2: reuse existing task-777 worktree (reused=true, dirty so rebase skipped).
        fs::write(Path::new(&wt1.path).join("dirty_marker.txt"), "wip\n").unwrap();
        let wt2 = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 777, 0).unwrap();
        assert!(wt2.reused);

        // Turn 2 commits only `turn2.txt` — diff must NOT sweep `legacy.md` from Turn 1.
        fs::remove_file(Path::new(&wt2.path).join("dirty_marker.txt")).unwrap();
        fs::write(Path::new(&wt2.path).join("turn2.txt"), "new\n").unwrap();
        git_output(&wt2.path, &["add", "turn2.txt"]).unwrap();
        git_output(&wt2.path, &["commit", "-m", "turn 2 change"]).unwrap();

        let diff = collect_diff(&wt2, 16 * 1024).expect("turn 2 diff expected");
        let paths: Vec<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["turn2.txt"], "reused worktree diff must not include legacy branch files: {:?}", paths);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn checkout_of_diverged_remote_branch_does_not_sweep_legacy_files_into_diff_or_lint() {
        let base = temp_dir("remote-branch-switch");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        // Simulate a long-lived remote feature branch `refs/remotes/origin/velox_stream`
        // with a legacy shell script that has never been touched by the current task.
        git_output(repo.to_str().unwrap(), &["checkout", "-b", "velox_stream"]).unwrap();
        fs::write(repo.join("legacy_script.sh"), "#!/bin/sh\necho hi\n").unwrap();
        git_output(repo.to_str().unwrap(), &["add", "legacy_script.sh"]).unwrap();
        git_output(repo.to_str().unwrap(), &["commit", "-m", "velox_stream legacy commit"]).unwrap();
        let velox_oid = git_output(repo.to_str().unwrap(), &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        git_output(repo.to_str().unwrap(), &["update-ref", "refs/remotes/origin/velox_stream", &velox_oid]).unwrap();
        git_output(repo.to_str().unwrap(), &["checkout", "-"]).unwrap();

        // Task worktree starts on main, then agent checks out origin/velox_stream (exact remote commit).
        let wt = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 11208, 0).unwrap();
        git_output(&wt.path, &["checkout", "--detach", &velox_oid]).unwrap();

        assert_eq!(diff_anchor(&wt), "HEAD", "exact remote branch commit must anchor to HEAD");
        assert!(collect_diff(&wt, 16 * 1024).is_none(), "must not sweep legacy remote branch files into diff/lint");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn scrub_ignored_artifacts_removes_heavy_dirs_and_preserves_symlinks() {
        let base = temp_dir("scrub-artifacts");
        let shared = base.join("shared-venvs");
        let wt = base.join("slot-0");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("keep.txt"), "ok").unwrap();
        fs::create_dir_all(wt.join("target/debug")).unwrap();
        fs::write(wt.join("target/debug/bin"), "blob").unwrap();
        fs::create_dir_all(wt.join(".tmp/scratch")).unwrap();
        fs::write(wt.join(".tmp/scratch/big.dat"), "blob").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&shared, wt.join(".tmp/venvs")).unwrap();

        scrub_ignored_artifacts(wt.to_str().unwrap());

        assert!(!wt.join("target").exists(), "target/ must be scrubbed");
        assert!(!wt.join(".tmp/scratch").exists(), "non-symlink .tmp/scratch must be scrubbed");
        #[cfg(unix)]
        {
            assert!(wt.join(".tmp/venvs").exists(), "shared infra symlink must be preserved");
            assert!(shared.join("keep.txt").exists(), "symlink target must never be modified");
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn gc_stale_worktrees_reclaims_inactive_tasks_and_keeps_active() {
        let base = temp_dir("gc-stale");
        let root = base.join("tasks");
        fs::create_dir_all(root.join("task-100")).unwrap();
        fs::create_dir_all(root.join("task-200")).unwrap();
        fs::create_dir_all(root.join("slot-0")).unwrap();
        let mut active = HashSet::new();
        active.insert(200i64);

        let removed = gc_stale_worktrees("", root.to_str().unwrap(), &active, 0);
        assert_eq!(removed, 1);
        assert!(!root.join("task-100").exists(), "inactive stale task-100 must be reclaimed");
        assert!(root.join("task-200").exists(), "active task-200 must be preserved");
        assert!(root.join("slot-0").exists(), "slot-0 pool dir must be preserved");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_commands_carry_bounded_memory_config_and_children_inherit_it() {
        let base = temp_dir("git-memory-bounds");
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let dir = repo.to_str().unwrap();

        let args: Vec<String> = git_command(dir, &["status", "--porcelain"])
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        for (key, value) in GIT_MEMORY_CONFIG {
            let expected = format!("{}={}", key, value);
            assert!(
                args.windows(2).any(|w| w[0] == "-c" && w[1] == expected),
                "missing {} in {:?}",
                expected,
                args
            );
        }
        assert_eq!(git_output(dir, &["config", "--get", "core.packedGitLimit"]).unwrap().trim(), "64m");
        assert_eq!(git_output(dir, &["config", "--get", "core.bigFileThreshold"]).unwrap().trim(), "1m");

        // `git worktree add` spawns a child `git reset --hard`; confirm a child
        // git process inherits the command-line bounds via the environment.
        git_output(dir, &["config", "alias.readbound", "!git config --get core.packedGitLimit"]).unwrap();
        assert_eq!(git_output(dir, &["readbound"]).unwrap().trim(), "64m");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn dirty_slot_finalize_quarantines_work_and_restores_warm_pool() {
        let base = temp_dir("slot-dirty");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 201, 0).unwrap();
        assert!(!wt.reused);
        assert_eq!(Path::new(&wt.path).file_name().unwrap(), "slot-0");
        fs::write(Path::new(&wt.path).join("untracked.txt"), "keep me\n").unwrap();
        fs::write(Path::new(&wt.path).join("README.md"), "modified\n").unwrap();

        let disp = finalize(&wt).unwrap();
        let retained = match &disp {
            WorktreeDisposition::Retained { path, has_commits, is_dirty, .. } => {
                assert!(!*has_commits);
                assert!(*is_dirty);
                path.clone()
            }
            other => panic!("expected quarantined retained worktree, got {:?}", other),
        };
        assert_ne!(retained, wt.path);
        assert!(Path::new(&retained).file_name().unwrap().to_str().unwrap().starts_with("retained-slot-0-"));
        assert_eq!(fs::read_to_string(Path::new(&retained).join("untracked.txt")).unwrap(), "keep me\n");
        assert_eq!(fs::read_to_string(Path::new(&retained).join("README.md")).unwrap(), "modified\n");
        assert!(!Path::new(&wt.path).exists(), "slot path must be free after quarantine");

        // Next task with the same slot gets a fresh clean slot-0 and keeps the retained work.
        let wt2 = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 202, 0).unwrap();
        assert!(!wt2.reused);
        assert_eq!(wt2.path, wt.path);
        assert!(is_clean(&wt2.path));
        assert!(Path::new(&retained).join("untracked.txt").is_file());

        // Clean finalize keeps the warm slot; the following task reuses it.
        assert_eq!(finalize(&wt2).unwrap(), WorktreeDisposition::Removed);
        let wt3 = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 203, 0).unwrap();
        assert!(wt3.reused);
        assert_eq!(wt3.path, wt2.path);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn committed_slot_finalize_quarantines_commits_and_restores_warm_pool() {
        let base = temp_dir("slot-committed");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 301, 1).unwrap();
        assert!(!wt.reused);
        fs::write(Path::new(&wt.path).join("fix.txt"), "done\n").unwrap();
        git_output(&wt.path, &["add", "fix.txt"]).unwrap();
        git_output(&wt.path, &["commit", "-m", "slot work"]).unwrap();

        let disp = finalize(&wt).unwrap();
        let retained = match &disp {
            WorktreeDisposition::Retained { path, has_commits, is_dirty, aligned, .. } => {
                assert!(*has_commits);
                assert!(!*is_dirty);
                assert!(aligned.is_none());
                path.clone()
            }
            other => panic!("expected quarantined retained worktree, got {:?}", other),
        };
        assert_ne!(retained, wt.path);
        assert!(Path::new(&retained).file_name().unwrap().to_str().unwrap().starts_with("retained-slot-1-"));
        assert_eq!(fs::read_to_string(Path::new(&retained).join("fix.txt")).unwrap(), "done\n");
        assert!(git_output(&retained, &["log", "--oneline", "-1"]).unwrap().contains("slot work"));
        assert!(!Path::new(&wt.path).exists(), "slot path must be free after quarantine");

        let wt2 = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 302, 1).unwrap();
        assert!(!wt2.reused);
        assert_eq!(wt2.path, wt.path);
        assert!(is_clean(&wt2.path));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn untracked_slot_prepare_quarantines_legacy_work_and_creates_clean_slot() {
        let base = temp_dir("slot-untracked");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        let wt = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 401, 2).unwrap();
        let slot_path = wt.path.clone();
        fs::create_dir_all(Path::new(&slot_path).join("e2e")).unwrap();
        fs::write(Path::new(&slot_path).join("e2e/probe_filesink.pid"), "12345\n").unwrap();
        assert!(!is_clean(&slot_path));

        let wt2 = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 402, 2).unwrap();
        assert!(!wt2.reused);
        assert_eq!(wt2.path, slot_path);
        assert!(is_clean(&wt2.path));

        let retained: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("retained-slot-2-"))
            .collect();
        assert_eq!(retained.len(), 1, "expected one quarantined slot dir, got {:?}", retained);
        let retained_path = root.join(&retained[0]);
        assert_eq!(fs::read_to_string(retained_path.join("e2e/probe_filesink.pid")).unwrap(), "12345\n");

        // A clean finalize keeps the warm slot, and the next task reuses it.
        assert_eq!(finalize(&wt2).unwrap(), WorktreeDisposition::Removed);
        let wt3 = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 403, 2).unwrap();
        assert!(wt3.reused);
        assert_eq!(wt3.path, slot_path);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn prepare_for_slot_after_fetch_reuses_warm_slot_and_repos_match_normalizes_paths() {
        let base = temp_dir("slot-after-fetch");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let repo_str = repo.to_str().unwrap();

        let wt = prepare_for_slot_after_fetch(repo_str, "HEAD", root.to_str().unwrap(), 501, 0).unwrap();
        assert!(!wt.reused);
        assert_eq!(finalize(&wt).unwrap(), WorktreeDisposition::Removed);
        let wt2 = prepare_for_slot_after_fetch(repo_str, "HEAD", root.to_str().unwrap(), 502, 0).unwrap();
        assert!(wt2.reused);
        assert_eq!(wt2.path, wt.path);

        assert!(repos_match(repo_str, &format!("{}/", repo_str)));
        assert!(repos_match(" /a/b/ ", "/a/b"));
        assert!(!repos_match(repo_str, base.to_str().unwrap()));
        assert!(!repos_match("", repo_str));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn orphaned_non_worktree_slot_dir_is_cleaned_before_worktree_add() {
        let base = temp_dir("slot-orphan-dir");
        let repo = base.join("repo");
        let root = base.join("tasks");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        // Simulate a leftover build directory inside `slot-1` without `.git`
        let orphan = root.join("slot-1").join("build64_release");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("stale.o"), "garbage").unwrap();

        let wt = prepare_for_slot(repo.to_str().unwrap(), "HEAD", root.to_str().unwrap(), 601, 1)
            .expect("prepare_for_slot must remove orphaned non-worktree dir and succeed");
        assert!(!wt.reused);
        assert!(Path::new(&wt.path).join(".git").exists());
        assert!(!Path::new(&wt.path).join("build64_release/stale.o").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
