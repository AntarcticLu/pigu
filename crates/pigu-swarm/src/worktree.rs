//! Git worktree isolation, inspection, diffing, serialized 3-way merging, and cleanup for Swarm workers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use pigu_schema::swarm::SwarmWorktreeStats;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::error::{SwarmError, SwarmResult};

const MAX_DIFF_BYTES: usize = 128 * 1024;
const MAX_UNTRACKED_PREVIEW_BYTES: u64 = 256 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Newly created isolated worktree metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    /// Absolute directory path of the isolated worktree.
    pub directory: String,
    /// Temporary Git branch checked out in the worktree.
    pub branch: String,
    /// Base `HEAD` commit hash recorded at worktree creation.
    pub base_commit: String,
}

/// Result of merging a worker's isolated worktree back into the main repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeMergeOutcome {
    /// True when the merge applied cleanly without conflict.
    pub ok: bool,
    /// Human-readable merge summary or conflict error.
    pub message: String,
    /// Relative paths of files touched by the merge.
    pub changed_files: Vec<String>,
    /// Commit SHA in the worktree branch that was merged, if any.
    pub merged_commit: Option<String>,
}

/// Global per-repository merge lock preventing parallel worktree merges from racing on the index.
fn repo_merge_lock(repo_root: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<BTreeMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map_lock = LOCKS.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()));
    if let Ok(mut guard) = map_lock.lock() {
        return Arc::clone(
            guard
                .entry(repo_root.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        );
    }
    Arc::new(Mutex::new(()))
}

struct GitOut {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

async fn run_git(cwd: &Path, args: &[&str], stdin_input: Option<&str>) -> SwarmResult<GitOut> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if stdin_input.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| SwarmError::Worktree(format!("failed to spawn git: {e}")))?;
    if let Some(payload) = stdin_input
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(payload.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let output = child
        .wait_with_output()
        .await
        .map_err(|e| SwarmError::Worktree(format!("git io error: {e}")))?;

    Ok(GitOut {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn sanitize_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "swarm".to_owned()
    } else {
        cleaned
    }
}

/// Checks whether `directory` is inside a valid Git working tree with at least one commit (`HEAD`).
pub async fn is_git_repo_with_head(directory: &Path) -> bool {
    if !directory.is_dir() {
        return false;
    }
    let Ok(inside) = run_git(directory, &["rev-parse", "--is-inside-work-tree"], None).await else {
        return false;
    };
    if inside.exit_code != 0 || inside.stdout.trim() != "true" {
        return false;
    }
    run_git(directory, &["rev-parse", "--verify", "HEAD"], None)
        .await
        .is_ok_and(|res| res.exit_code == 0 && !res.stdout.trim().is_empty())
}

/// Creates a dedicated Git worktree and branch for `worker_name` under `<data_dir>/swarm-worktrees/<swarm_id>/`.
pub async fn create_worktree(
    base_dir: &Path,
    data_dir: &Path,
    swarm_id: &str,
    worker_name: &str,
) -> SwarmResult<CreatedWorktree> {
    let head = run_git(base_dir, &["rev-parse", "HEAD"], None).await?;
    if head.exit_code != 0 || head.stdout.trim().is_empty() {
        return Err(SwarmError::Worktree(format!(
            "cannot create worktree: repository has no HEAD commit ({})",
            head.stderr.trim()
        )));
    }
    let base_commit = head.stdout.trim().to_owned();
    let swarm_seg = sanitize_segment(swarm_id);
    let root = data_dir.join("swarm-worktrees").join(&swarm_seg);
    tokio::fs::create_dir_all(&root).await?;

    let slug = sanitize_segment(worker_name);
    let suffix_num = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() % 1_000_000);
    let directory = root.join(format!("{slug}-{suffix_num}"));
    let tail = &swarm_seg[swarm_seg.len().saturating_sub(8)..];
    let branch = format!("pigu-swarm/{tail}-{slug}-{suffix_num}");

    let dir_str = directory.display().to_string();
    let added = run_git(
        base_dir,
        &["worktree", "add", "-b", &branch, &dir_str, &base_commit],
        None,
    )
    .await?;
    if added.exit_code != 0 {
        let msg = if added.stderr.trim().is_empty() {
            added.stdout.trim()
        } else {
            added.stderr.trim()
        };
        return Err(SwarmError::Worktree(format!(
            "failed to create git worktree for `{worker_name}`: {msg}"
        )));
    }

    Ok(CreatedWorktree {
        directory: dir_str,
        branch,
        base_commit,
    })
}

/// Inspects changed and untracked files in a worker's isolated worktree relative to `base_commit`.
pub async fn inspect_worktree(
    directory: &Path,
    branch: Option<&str>,
    base_commit: Option<&str>,
    merged: bool,
) -> SwarmWorktreeStats {
    let dir_str = directory.display().to_string();
    if !directory.is_dir() {
        return SwarmWorktreeStats {
            directory: dir_str,
            branch: branch.map(ToOwned::to_owned),
            changed_files: 0,
            files: Vec::new(),
            merged: merged.then_some(true),
        };
    }

    let base = base_commit.filter(|s| !s.is_empty()).unwrap_or("HEAD");
    let diff_args = ["-c", "core.quotePath=false", "diff", "--name-only", base];
    let untracked_args = [
        "-c",
        "core.quotePath=false",
        "ls-files",
        "--others",
        "--exclude-standard",
    ];
    let (tracked, untracked) = tokio::join!(
        run_git(directory, &diff_args, None),
        run_git(directory, &untracked_args, None)
    );

    let mut set = BTreeSet::new();
    for res in [tracked, untracked] {
        if let Ok(out) = res
            && out.exit_code == 0
        {
            for line in out.stdout.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    set.insert(trimmed.to_owned());
                }
            }
        }
    }

    let files: Vec<String> = set.into_iter().collect();
    SwarmWorktreeStats {
        directory: dir_str,
        branch: branch.map(ToOwned::to_owned),
        changed_files: files.len(),
        files,
        merged: merged.then_some(true),
    }
}

/// Produces a bounded unified diff (including previews of untracked text files) for a worker's worktree.
pub async fn diff_worktree(directory: &Path, base_commit: Option<&str>) -> (String, Vec<String>) {
    if !directory.is_dir() {
        return (String::new(), Vec::new());
    }
    let stats = inspect_worktree(directory, None, base_commit, false).await;
    let base = base_commit.filter(|s| !s.is_empty()).unwrap_or("HEAD");

    let mut chunks = Vec::new();
    if let Ok(tracked) = run_git(
        directory,
        &["-c", "core.quotePath=false", "diff", base],
        None,
    )
    .await
        && tracked.exit_code == 0
        && !tracked.stdout.trim().is_empty()
    {
        chunks.push(tracked.stdout.trim_end().to_owned());
    }

    if let Ok(untracked) = run_git(
        directory,
        &[
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
        ],
        None,
    )
    .await
        && untracked.exit_code == 0
    {
        for rel in untracked
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            let abs = directory.join(rel);
            let Ok(meta) = tokio::fs::metadata(&abs).await else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if meta.len() > MAX_UNTRACKED_PREVIEW_BYTES {
                chunks.push(format!(
                    "diff --git a/{rel} b/{rel}\nnew file\n... [file omitted: {} KB exceeds preview limit]",
                    meta.len() / 1024
                ));
                continue;
            }
            let Ok(bytes) = tokio::fs::read(&abs).await else {
                continue;
            };
            if bytes.iter().take(2048).any(|&b| b == 0) {
                chunks.push(format!("diff --git a/{rel} b/{rel}\nnew binary file"));
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            let added: Vec<String> = text.lines().take(200).map(|l| format!("+{l}")).collect();
            chunks.push(format!(
                "diff --git a/{rel} b/{rel}\nnew file\n--- /dev/null\n+++ b/{rel}\n{}",
                added.join("\n")
            ));
        }
    }

    let mut combined = chunks.join("\n\n");
    if combined.len() > MAX_DIFF_BYTES {
        let mut boundary = MAX_DIFF_BYTES;
        while !combined.is_char_boundary(boundary) && boundary > 0 {
            boundary -= 1;
        }
        combined.truncate(boundary);
        combined.push_str("\n\n... [diff truncated at 128 KB]");
    }
    (combined, stats.files)
}

/// Serialized 3-way merge of a worker's isolated worktree back into the main repository working tree.
pub async fn merge_worktree(
    base_dir: &Path,
    worktree_dir: &Path,
    base_commit: Option<&str>,
    worker_name: &str,
) -> WorktreeMergeOutcome {
    if !worktree_dir.is_dir() {
        return WorktreeMergeOutcome {
            ok: false,
            message: format!("Worktree directory does not exist for `{worker_name}`."),
            changed_files: Vec::new(),
            merged_commit: None,
        };
    }

    let apply_root = run_git(base_dir, &["rev-parse", "--show-toplevel"], None)
        .await
        .ok()
        .filter(|r| r.exit_code == 0 && !r.stdout.trim().is_empty())
        .map_or_else(
            || base_dir.to_path_buf(),
            |r| PathBuf::from(r.stdout.trim()),
        );

    let lock = repo_merge_lock(&apply_root.display().to_string());
    let _guard = lock.lock().await;

    let base = match base_commit.filter(|s| !s.is_empty()) {
        Some(b) => b.to_owned(),
        None => match run_git(worktree_dir, &["rev-parse", "HEAD"], None).await {
            Ok(res) if res.exit_code == 0 && !res.stdout.trim().is_empty() => {
                res.stdout.trim().to_owned()
            }
            _ => {
                return WorktreeMergeOutcome {
                    ok: false,
                    message: format!("Cannot determine base commit for `{worker_name}` worktree."),
                    changed_files: Vec::new(),
                    merged_commit: None,
                };
            }
        },
    };

    // Snapshot any uncommitted edits in the worker's worktree onto its temporary branch first.
    if let Ok(dirty) = run_git(
        worktree_dir,
        &["-c", "core.quotePath=false", "status", "--porcelain"],
        None,
    )
    .await
        && dirty.exit_code == 0
        && !dirty.stdout.trim().is_empty()
    {
        if let Ok(staged) = run_git(worktree_dir, &["add", "-A"], None).await
            && staged.exit_code != 0
        {
            return WorktreeMergeOutcome {
                ok: false,
                message: format!(
                    "Failed to stage worktree changes for `{worker_name}`: {}",
                    staged.stderr.trim()
                ),
                changed_files: Vec::new(),
                merged_commit: None,
            };
        }
        let commit_msg = format!("swarm({worker_name}): worktree changes");
        if let Ok(committed) = run_git(
            worktree_dir,
            &[
                "-c",
                "user.name=Pigu Swarm",
                "-c",
                "user.email=swarm@pigu.local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--no-verify",
                "-m",
                &commit_msg,
            ],
            None,
        )
        .await
            && committed.exit_code != 0
            && !committed.stdout.contains("nothing to commit")
        {
            return WorktreeMergeOutcome {
                ok: false,
                message: format!(
                    "Failed to commit worktree snapshot for `{worker_name}`: {}",
                    committed.stderr.trim()
                ),
                changed_files: Vec::new(),
                merged_commit: None,
            };
        }
    }

    let range = format!("{base}..HEAD");
    let files: Vec<String> = run_git(
        worktree_dir,
        &["-c", "core.quotePath=false", "diff", "--name-only", &range],
        None,
    )
    .await
    .ok()
    .filter(|r| r.exit_code == 0)
    .map(|r| {
        r.stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    })
    .unwrap_or_default();

    if files.is_empty() {
        return WorktreeMergeOutcome {
            ok: true,
            message: format!("No changes in `{worker_name}` worktree to merge."),
            changed_files: Vec::new(),
            merged_commit: None,
        };
    }

    let patch = match run_git(
        worktree_dir,
        &["-c", "core.quotePath=false", "diff", "--binary", &range],
        None,
    )
    .await
    {
        Ok(res) if res.exit_code == 0 && !res.stdout.is_empty() => res.stdout,
        Ok(res) => {
            return WorktreeMergeOutcome {
                ok: false,
                message: format!(
                    "Failed generating patch from `{worker_name}` worktree: {}",
                    res.stderr.trim()
                ),
                changed_files: files,
                merged_commit: None,
            };
        }
        Err(err) => {
            return WorktreeMergeOutcome {
                ok: false,
                message: err.to_string(),
                changed_files: files,
                merged_commit: None,
            };
        }
    };

    match run_git(
        &apply_root,
        &["apply", "--3way", "--whitespace=nowarn"],
        Some(&patch),
    )
    .await
    {
        Ok(applied) if applied.exit_code == 0 => {
            let merged_commit = run_git(worktree_dir, &["rev-parse", "HEAD"], None)
                .await
                .ok()
                .filter(|r| r.exit_code == 0 && !r.stdout.trim().is_empty())
                .map(|r| r.stdout.trim().to_owned());
            let plural = if files.len() == 1 { "" } else { "s" };
            WorktreeMergeOutcome {
                ok: true,
                message: format!(
                    "Merged {} file{plural} from `{worker_name}` into main workspace.",
                    files.len()
                ),
                changed_files: files,
                merged_commit,
            }
        }
        Ok(applied) => WorktreeMergeOutcome {
            ok: false,
            message: format!(
                "Merge conflict applying `{worker_name}` changes: {}",
                if applied.stderr.trim().is_empty() {
                    applied.stdout.trim()
                } else {
                    applied.stderr.trim()
                }
            ),
            changed_files: files,
            merged_commit: None,
        },
        Err(err) => WorktreeMergeOutcome {
            ok: false,
            message: err.to_string(),
            changed_files: files,
            merged_commit: None,
        },
    }
}

/// Force-removes a worker's isolated Git worktree and deletes its temporary branch.
pub async fn remove_worktree(base_dir: &Path, worktree_dir: &Path, branch: Option<&str>) {
    if base_dir.is_dir() {
        let wt_str = worktree_dir.display().to_string();
        let _ = run_git(base_dir, &["worktree", "remove", "--force", &wt_str], None).await;
    }
    if worktree_dir.exists() {
        let _ = tokio::fs::remove_dir_all(worktree_dir).await;
    }
    if let Some(b) = branch.filter(|s| !s.is_empty())
        && base_dir.is_dir()
    {
        let _ = run_git(base_dir, &["branch", "-D", b], None).await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn creates_inspects_diffs_merges_and_removes_isolated_worktree() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&repo).unwrap();

        assert!(!is_git_repo_with_head(&repo).await);
        run_git(&repo, &["init"], None).await.unwrap();
        std::fs::write(repo.join("README.md"), "# Base\n").unwrap();
        run_git(&repo, &["add", "."], None).await.unwrap();
        run_git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@pigu.local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "init",
            ],
            None,
        )
        .await
        .unwrap();
        assert!(is_git_repo_with_head(&repo).await);

        let wt = create_worktree(&repo, &data, "ses_swarm_1", "frontend")
            .await
            .unwrap();
        let wt_path = PathBuf::from(&wt.directory);
        std::fs::write(wt_path.join("feature.txt"), "hello from worktree\n").unwrap();

        let stats =
            inspect_worktree(&wt_path, Some(&wt.branch), Some(&wt.base_commit), false).await;
        assert_eq!(stats.changed_files, 1);
        assert_eq!(stats.files, vec!["feature.txt"]);

        let (diff_text, diff_files) = diff_worktree(&wt_path, Some(&wt.base_commit)).await;
        assert!(diff_text.contains("hello from worktree"));
        assert_eq!(diff_files, vec!["feature.txt"]);

        let merge = merge_worktree(&repo, &wt_path, Some(&wt.base_commit), "frontend").await;
        assert!(merge.ok, "merge failed: {}", merge.message);
        assert_eq!(
            std::fs::read_to_string(repo.join("feature.txt")).unwrap(),
            "hello from worktree\n"
        );

        remove_worktree(&repo, &wt_path, Some(&wt.branch)).await;
        assert!(!wt_path.exists());
    }
}
