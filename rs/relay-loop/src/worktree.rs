// Per-task git worktree lifecycle for relay-loop.
//
// When `worktree_repo` is configured, every claimed task runs in its own
// detached git worktree so concurrent slots never touch the same checkout.
// On finish, a clean worktree with no new commits is removed; a worktree with
// commits or uncommitted changes is retained and reported.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct TaskWorktree {
    pub repo: String,
    pub path: String,
    pub base_oid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeDisposition {
    Removed,
    Retained {
        path: String,
        has_commits: bool,
        is_dirty: bool,
        branch: Option<String>,
    },
}

impl WorktreeDisposition {
    pub fn note(&self) -> String {
        match self {
            WorktreeDisposition::Removed => "worktree removed (clean)".to_string(),
            WorktreeDisposition::Retained { path, has_commits, is_dirty, branch } => {
                let reason = match (*has_commits, *is_dirty) {
                    (true, true) => "commits+dirty",
                    (true, false) => "commits",
                    (false, true) => "dirty",
                    (false, false) => "retained",
                };
                match branch {
                    Some(b) => format!("worktree retained ({}, branch {}): {}", reason, b, path),
                    None => format!("worktree retained ({}): {}", reason, path),
                }
            }
        }
    }
}

fn git_output(dir: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git {:?} spawn failed: {}", args, e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git -C {} {:?} failed: {}", dir, args, stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn pick_worktree_path(abs_root: &Path, task_id: i64) -> PathBuf {
    let base = abs_root.join(format!("task-{}", task_id));
    if !base.exists() {
        return base;
    }
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    abs_root.join(format!("task-{}-{}", task_id, ms))
}

/// Materialize an isolated detached git worktree for a claimed task.
pub fn prepare(repo: &str, base_ref: &str, root: &str, task_id: i64) -> Result<TaskWorktree, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("worktree_repo is empty".to_string());
    }
    let base = if base_ref.trim().is_empty() { "HEAD" } else { base_ref.trim() };
    let base_oid = git_output(repo, &["rev-parse", "--verify", base])?.trim().to_string();
    if base_oid.is_empty() {
        return Err(format!("could not resolve base ref '{}' in {}", base, repo));
    }
    fs::create_dir_all(root).map_err(|e| format!("create worktree root {}: {}", root, e))?;
    let abs_root = fs::canonicalize(root)
        .map_err(|e| format!("canonicalize worktree root {}: {}", root, e))?;
    // Prune stale metadata left by a crashed previous run before creating a new worktree.
    let _ = git_output(repo, &["worktree", "prune"]);
    let wt_path = pick_worktree_path(&abs_root, task_id);
    let wt_str = wt_path.to_string_lossy().to_string();
    git_output(repo, &["worktree", "add", "--detach", &wt_str, &base_oid])?;
    Ok(TaskWorktree {
        repo: repo.to_string(),
        path: wt_str,
        base_oid,
    })
}

/// Inspect a task worktree after the runner exits: remove it if clean with no
/// new commits, otherwise retain it so commits or uncommitted edits are never lost.
pub fn finalize(wt: &TaskWorktree) -> Result<WorktreeDisposition, String> {
    if !Path::new(&wt.path).exists() {
        let _ = git_output(&wt.repo, &["worktree", "prune"]);
        return Ok(WorktreeDisposition::Removed);
    }
    let head_oid = git_output(&wt.path, &["rev-parse", "HEAD"])?.trim().to_string();
    let has_commits = head_oid != wt.base_oid;
    let status = git_output(&wt.path, &["status", "--porcelain"])?;
    let is_dirty = !status.trim().is_empty();
    let branch = git_output(&wt.path, &["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if !has_commits && !is_dirty {
        if git_output(&wt.repo, &["worktree", "remove", &wt.path]).is_err() {
            git_output(&wt.repo, &["worktree", "remove", "--force", &wt.path])?;
        }
        let _ = git_output(&wt.repo, &["worktree", "prune"]);
        return Ok(WorktreeDisposition::Removed);
    }

    Ok(WorktreeDisposition::Retained {
        path: wt.path.clone(),
        has_commits,
        is_dirty,
        branch,
    })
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
    fn invalid_repo_returns_error() {
        let base = temp_dir("invalid");
        let not_repo = base.join("plain");
        let root = base.join("tasks");
        fs::create_dir_all(&not_repo).unwrap();
        let err = prepare(not_repo.to_str().unwrap(), "", root.to_str().unwrap(), 9).unwrap_err();
        assert!(err.contains("failed"), "unexpected error: {}", err);
        let _ = fs::remove_dir_all(&base);
    }
}
