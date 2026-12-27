//! Shadow-Git workspace snapshot store for reversible multi-turn session rollbacks.
//!
//! Captures content-addressed Git trees of a Git worktree inside a private shadow Git directory
//! (`<data_dir>/snapshot/<project_id>/<worktree_hash>`) without ever modifying the user's own
//! `.git/index`, `.git/HEAD`, or commit history. Because snapshots inspect the real filesystem
//! before and after each step, file rollback works identically for cloud API tools and all 9
//! native CLI agent engines (Codex, Claude, Antigravity, `DeepSeek` Harness, Cursor, `OpenCode`,
//! Pi, Grok, `WorkBuddy`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use pigu_schema::vcs::{FileChangeStatus, FileDiffInfo};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{HostError, HostResult};
use crate::git::find_git_root;

const MAX_UNTRACKED_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TOTAL_PATCH_BYTES: usize = 10_000_000;

const SHADOW_GIT_CONFIG: &str = "\
[core]
\tautocrlf = false
\tfsmonitor = false
\tlongpaths = true
\tsymlinks = true
\tquotepath = false
[gc]
\tauto = 0
";

const GIT_BASE_ARGS: &[&str] = &[
    "--no-optional-locks",
    "-c",
    "core.autocrlf=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.longpaths=true",
    "-c",
    "core.symlinks=true",
    "-c",
    "core.quotepath=false",
];

fn shadow_locks() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_for_shadow_dir(shadow_dir: &Path) -> Arc<Mutex<()>> {
    let mut map = shadow_locks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        map.entry(shadow_dir.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

/// Content-addressed shadow-Git snapshot service rooted under `<data_dir>/snapshot/`.
#[derive(Debug, Clone)]
pub struct SnapshotStore {
    data_dir: PathBuf,
}

#[derive(Debug, Clone)]
struct ResolvedRepo {
    worktree: PathBuf,
    source_git_dir: PathBuf,
    source_common_dir: PathBuf,
    shadow_dir: PathBuf,
    scope: String,
}

struct TempPathGuard(PathBuf);

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = std::fs::remove_dir_all(&self.0);
        } else {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

impl SnapshotStore {
    /// Creates a new snapshot store rooted inside `data_dir` (e.g. `~/.local/share/pigu`).
    #[must_use]
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Captures the current workspace state as a shadow-Git tree ID.
    ///
    /// Returns `Ok(None)` when `directory` is not inside a Git repository so non-Git
    /// directories (such as `$HOME`) are never scanned.
    pub fn capture(&self, project_id: &str, directory: &Path) -> HostResult<Option<String>> {
        let Some(repo) = self.resolve_repo(project_id, directory)? else {
            return Ok(None);
        };
        let lock = lock_for_shadow_dir(&repo.shadow_dir);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        ensure_shadow_repo(&repo)?;
        let tree_id = capture_tree(&repo)?;
        Ok(Some(tree_id))
    }

    /// Lists non-ignored project-relative paths changed between `from_tree` and `to_tree`.
    pub fn changed_files(
        &self,
        project_id: &str,
        directory: &Path,
        from_tree: &str,
        to_tree: &str,
    ) -> HostResult<Vec<String>> {
        if from_tree == to_tree {
            return Ok(Vec::new());
        }
        let Some(repo) = self.resolve_repo(project_id, directory)? else {
            return Ok(Vec::new());
        };
        if !repo.shadow_dir.join("HEAD").is_file() {
            return Ok(Vec::new());
        }
        let raw = run_shadow_git(
            &repo,
            None,
            None,
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                from_tree,
                to_tree,
            ],
        )?;
        let paths = split_nul_paths(&raw);
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let ignored = check_ignored(&repo.worktree, &paths)?;
        Ok(paths.into_iter().filter(|p| !ignored.contains(p)).collect())
    }

    /// Computes structured unified diffs between `from_tree` and `to_tree` for `paths`
    /// using default 3 lines of hunk context.
    pub fn diff_trees(
        &self,
        project_id: &str,
        directory: &Path,
        from_tree: &str,
        to_tree: &str,
        paths: &[String],
    ) -> HostResult<Vec<FileDiffInfo>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        self.diff_trees_with_context(project_id, directory, from_tree, to_tree, paths, Some(3))
    }

    /// Computes structured unified diffs between `from_tree` and `to_tree`, optionally filtered to
    /// `paths` (when empty, diffs all non-ignored changed paths) with `context` lines around hunks
    /// (`None` uses full-file context matching `GET /api/session/{id}/diff`).
    pub fn diff_trees_with_context(
        &self,
        project_id: &str,
        directory: &Path,
        from_tree: &str,
        to_tree: &str,
        paths: &[String],
        context: Option<u32>,
    ) -> HostResult<Vec<FileDiffInfo>> {
        if from_tree == to_tree {
            return Ok(Vec::new());
        }
        let Some(repo) = self.resolve_repo(project_id, directory)? else {
            return Ok(Vec::new());
        };
        if !repo.shadow_dir.join("HEAD").is_file() {
            return Ok(Vec::new());
        }

        let mut base_args: Vec<String> = vec![
            "--literal-pathspecs".to_owned(),
            "diff".to_owned(),
            "--no-renames".to_owned(),
            "--name-status".to_owned(),
            "-z".to_owned(),
            from_tree.to_owned(),
            to_tree.to_owned(),
        ];
        if !paths.is_empty() {
            base_args.push("--".to_owned());
            base_args.extend(paths.iter().cloned());
        }
        let name_status_refs: Vec<&str> = base_args.iter().map(String::as_str).collect();
        let name_status_raw = run_shadow_git(&repo, None, None, &name_status_refs)?;

        let mut numstat_args: Vec<String> = vec![
            "--literal-pathspecs".to_owned(),
            "diff".to_owned(),
            "--no-renames".to_owned(),
            "--numstat".to_owned(),
            "-z".to_owned(),
            from_tree.to_owned(),
            to_tree.to_owned(),
        ];
        if !paths.is_empty() {
            numstat_args.push("--".to_owned());
            numstat_args.extend(paths.iter().cloned());
        }
        let numstat_refs: Vec<&str> = numstat_args.iter().map(String::as_str).collect();
        let numstat_raw = run_shadow_git(&repo, None, None, &numstat_refs)?;

        let unified_flag = format!("--unified={}", context.unwrap_or(2_147_483_647));
        let mut patch_args: Vec<String> = vec![
            "--literal-pathspecs".to_owned(),
            "diff".to_owned(),
            "--no-renames".to_owned(),
            "--no-ext-diff".to_owned(),
            unified_flag,
            from_tree.to_owned(),
            to_tree.to_owned(),
        ];
        if !paths.is_empty() {
            patch_args.push("--".to_owned());
            patch_args.extend(paths.iter().cloned());
        }
        let patch_refs: Vec<&str> = patch_args.iter().map(String::as_str).collect();
        let patch_raw = run_shadow_git(&repo, None, None, &patch_refs).unwrap_or_default();

        let entries = parse_name_status(&name_status_raw);
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let stats = parse_numstat(&numstat_raw);
        let patches = split_patches_by_file(&patch_raw, &entries);
        let all_files: Vec<String> = entries.iter().map(|(file, _)| file.clone()).collect();
        let ignored = check_ignored(&repo.worktree, &all_files)?;

        let mut diffs = Vec::new();
        for (file, status) in entries {
            if ignored.contains(&file) {
                continue;
            }
            let (binary, additions, deletions) = stats.get(&file).copied().unwrap_or((false, 0, 0));
            let patch = if binary {
                String::new()
            } else {
                patches
                    .get(&file)
                    .cloned()
                    .unwrap_or_else(|| empty_patch(&file))
            };
            diffs.push(FileDiffInfo {
                file,
                patch,
                additions,
                deletions,
                status,
                more: None,
            });
        }
        Ok(diffs)
    }

    /// Restores selected project-relative paths from their corresponding shadow-Git trees.
    ///
    /// A path absent from its target tree is deleted from disk; paths not in `files` are untouched.
    pub fn restore_files(
        &self,
        project_id: &str,
        directory: &Path,
        files: &BTreeMap<String, String>,
    ) -> HostResult<()> {
        if files.is_empty() {
            return Ok(());
        }
        let Some(repo) = self.resolve_repo(project_id, directory)? else {
            return Ok(());
        };
        if !repo.shadow_dir.join("HEAD").is_file() {
            return Ok(());
        }

        // Validate every path stays strictly inside the worktree before mutating anything on disk.
        for rel_path in files.keys() {
            validate_relative_path(rel_path)?;
        }

        let lock = lock_for_shadow_dir(&repo.shadow_dir);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // Group paths by target tree ID for batched ls-tree + checkout.
        let mut by_tree: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (rel_path, tree_id) in files {
            by_tree
                .entry(tree_id.as_str())
                .or_default()
                .push(rel_path.as_str());
        }

        let tmp_index = repo
            .shadow_dir
            .join(format!("index.restore.{}", Uuid::new_v4().simple()));
        let _tmp_guard = TempPathGuard(tmp_index.clone());

        for (tree_id, rel_paths) in by_tree {
            let present = paths_in_tree(&repo, tree_id, &rel_paths)?;
            let mut to_checkout: Vec<&str> = Vec::new();
            for rel_path in rel_paths {
                if present.contains(rel_path) {
                    to_checkout.push(rel_path);
                } else {
                    let abs = repo.worktree.join(rel_path);
                    if abs.is_dir() && !abs.is_symlink() {
                        let _ = std::fs::remove_dir_all(&abs);
                    } else if let Err(err) = std::fs::remove_file(&abs)
                        && err.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(HostError::Io(err));
                    }
                }
            }

            if !to_checkout.is_empty() {
                // Remove stale temp index between different trees so checkout reads cleanly.
                let _ = std::fs::remove_file(&tmp_index);
                let mut args = vec!["checkout", tree_id, "--"];
                args.extend(to_checkout.iter().copied());
                run_shadow_git(&repo, Some(&tmp_index), None, &args)?;
            }
        }
        Ok(())
    }

    fn resolve_repo(&self, project_id: &str, directory: &Path) -> HostResult<Option<ResolvedRepo>> {
        if !directory.is_dir() {
            return Ok(None);
        }
        let Some(worktree) = find_git_root(directory) else {
            return Ok(None);
        };
        let canonical_dir = crate::fs::canonicalize_clean(directory)
            .unwrap_or_else(|_| crate::fs::strip_windows_verbatim_path(directory.to_path_buf()));
        let scope = canonical_dir
            .strip_prefix(&worktree)
            .ok()
            .and_then(|rel| {
                let s = rel.to_string_lossy().replace('\\', "/");
                if s.is_empty() { None } else { Some(s) }
            })
            .unwrap_or_else(|| ".".to_owned());

        let (source_git_dir, source_common_dir) = resolve_source_git_dirs(&worktree)?;
        let safe_project: String = project_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let mut hasher = Sha256::new();
        hasher.update(worktree.to_string_lossy().as_bytes());
        let worktree_hash = hex::encode(hasher.finalize());
        let short_hash = &worktree_hash[..16];
        let shadow_dir = self
            .data_dir
            .join("snapshot")
            .join(if safe_project.is_empty() {
                "default"
            } else {
                &safe_project
            })
            .join(short_hash);

        Ok(Some(ResolvedRepo {
            worktree,
            source_git_dir,
            source_common_dir,
            shadow_dir,
            scope,
        }))
    }
}

fn validate_relative_path(rel_path: &str) -> HostResult<()> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() {
        return Err(HostError::InvalidInput {
            message: "Snapshot path cannot be empty".into(),
            kind: Some("snapshot".into()),
            field: Some("file".into()),
        });
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(HostError::InvalidInput {
            message: format!("Snapshot path must be relative: {trimmed}"),
            kind: Some("snapshot".into()),
            field: Some("file".into()),
        });
    }
    let mut first = true;
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                if first && seg == ".git" {
                    return Err(HostError::InvalidInput {
                        message: format!("Refusing to modify .git path: {trimmed}"),
                        kind: Some("snapshot".into()),
                        field: Some("file".into()),
                    });
                }
                first = false;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HostError::InvalidInput {
                    message: format!("Snapshot path escapes workspace: {trimmed}"),
                    kind: Some("snapshot".into()),
                    field: Some("file".into()),
                });
            }
        }
    }
    Ok(())
}

fn resolve_source_git_dirs(worktree: &Path) -> HostResult<(PathBuf, PathBuf)> {
    let output = Command::new("git")
        .args(GIT_BASE_ARGS)
        .current_dir(worktree)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ])
        .output()
        .map_err(|err| HostError::Vcs(format!("failed to execute git rev-parse: {err}")))?;
    if !output.status.success() {
        let fallback = worktree.join(".git");
        return Ok((fallback.clone(), fallback));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let git_dir = lines
        .next()
        .map_or_else(|| worktree.join(".git"), PathBuf::from);
    let common_dir = lines.next().map_or_else(|| git_dir.clone(), PathBuf::from);
    Ok((git_dir, common_dir))
}

fn ensure_shadow_repo(repo: &ResolvedRepo) -> HostResult<()> {
    if repo.shadow_dir.join("HEAD").is_file() {
        return Ok(());
    }
    if let Some(parent) = repo.shadow_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_dir = repo
        .shadow_dir
        .with_extension(format!("init-{}", Uuid::new_v4().simple()));
    let _tmp_guard = TempPathGuard(tmp_dir.clone());
    std::fs::create_dir_all(&tmp_dir)?;

    let init = Command::new("git")
        .args(GIT_BASE_ARGS)
        .arg("--git-dir")
        .arg(&tmp_dir)
        .arg("init")
        .arg("-q")
        .current_dir(&repo.worktree)
        .output()
        .map_err(|err| HostError::Vcs(format!("failed to initialize shadow git store: {err}")))?;
    if !init.status.success() {
        let stderr = String::from_utf8_lossy(&init.stderr);
        return Err(HostError::Vcs(format!(
            "shadow git init failed: {}",
            stderr.trim()
        )));
    }

    let config_path = tmp_dir.join("config");
    if let Ok(existing) = std::fs::read_to_string(&config_path) {
        let updated = format!("{existing}\n{SHADOW_GIT_CONFIG}");
        let _ = std::fs::write(&config_path, updated);
    }

    let source_objects = repo.source_common_dir.join("objects");
    if source_objects.is_dir() {
        let info_dir = tmp_dir.join("objects").join("info");
        std::fs::create_dir_all(&info_dir)?;
        std::fs::write(
            info_dir.join("alternates"),
            format!("{}\n", source_objects.display()),
        )?;
    }

    // Seed shadow index from source index when not split-index for faster initial tree capture.
    let source_index = repo.source_git_dir.join("index");
    if source_index.is_file() && !has_split_index(&repo.source_git_dir) {
        let _ = std::fs::copy(&source_index, tmp_dir.join("index"));
    }

    if let Err(err) = std::fs::rename(&tmp_dir, &repo.shadow_dir)
        && !repo.shadow_dir.join("HEAD").is_file()
    {
        return Err(HostError::Io(err));
    }
    Ok(())
}

fn has_split_index(git_dir: &Path) -> bool {
    std::fs::read_dir(git_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("sharedindex."))
        })
}

fn capture_tree(repo: &ResolvedRepo) -> HostResult<String> {
    let store_index = repo.shadow_dir.join("index");
    let tmp_index = repo
        .shadow_dir
        .join(format!("index.tmp.{}", Uuid::new_v4().simple()));
    let _tmp_guard = TempPathGuard(tmp_index.clone());

    if store_index.is_file() {
        std::fs::copy(&store_index, &tmp_index)?;
    }

    let tracked_raw = run_shadow_git(
        repo,
        Some(&tmp_index),
        None,
        &[
            "--literal-pathspecs",
            "diff-files",
            "--name-only",
            "-z",
            "--",
            &repo.scope,
        ],
    )?;
    let tracked: Vec<String> = split_nul_paths(&tracked_raw)
        .into_iter()
        .map(|p| p.trim_end_matches('/').to_owned())
        .filter(|p| !p.is_empty())
        .collect();

    let source_exclude = repo.source_common_dir.join("info").join("exclude");
    let exclude_arg = source_exclude
        .is_file()
        .then(|| format!("--exclude-from={}", source_exclude.display()));
    let mut untracked_args = vec![
        "--literal-pathspecs",
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
    ];
    if let Some(ref flag) = exclude_arg {
        untracked_args.push(flag.as_str());
    }
    untracked_args.push("--");
    untracked_args.push(&repo.scope);
    let untracked_raw = run_shadow_git(repo, Some(&tmp_index), None, &untracked_args)?;
    let untracked: Vec<String> = split_nul_paths(&untracked_raw)
        .into_iter()
        .map(|p| p.trim_end_matches('/').to_owned())
        .filter(|p| !p.is_empty())
        .collect();

    let mut candidates = Vec::with_capacity(tracked.len() + untracked.len());
    candidates.extend(tracked.iter().cloned());
    candidates.extend(untracked.iter().cloned());

    if !candidates.is_empty() {
        let excluded = check_ignored(&repo.worktree, &candidates)?;
        let oversized: HashSet<String> = untracked
            .iter()
            .filter(|p| !excluded.contains(*p))
            .filter(|p| {
                std::fs::symlink_metadata(repo.worktree.join(p))
                    .is_ok_and(|meta| meta.is_file() && meta.len() > MAX_UNTRACKED_FILE_BYTES)
            })
            .cloned()
            .collect();

        let removed: Vec<&str> = tracked
            .iter()
            .filter(|p| excluded.contains(*p))
            .map(String::as_str)
            .collect();
        if !removed.is_empty() {
            let stdin = join_nul_paths(&removed);
            run_shadow_git(
                repo,
                Some(&tmp_index),
                Some(&stdin),
                &["update-index", "--force-remove", "-z", "--stdin"],
            )?;
        }

        let mut added: Vec<&str> = candidates
            .iter()
            .filter(|p| !excluded.contains(*p) && !oversized.contains(*p))
            .map(String::as_str)
            .collect();
        // Repeat tracked embedded git repos so update-index records gitlinks cleanly.
        let embedded: Vec<&str> = tracked
            .iter()
            .filter(|p| !excluded.contains(*p) && repo.worktree.join(p).join(".git").exists())
            .map(String::as_str)
            .collect();
        added.extend(embedded);

        if !added.is_empty() {
            let stdin = join_nul_paths(&added);
            run_shadow_git(
                repo,
                Some(&tmp_index),
                Some(&stdin),
                &[
                    "update-index",
                    "--add",
                    "--remove",
                    "--replace",
                    "-z",
                    "--stdin",
                ],
            )?;
        }
    }

    let tree_id = run_shadow_git(repo, Some(&tmp_index), None, &["write-tree"])?
        .trim()
        .to_owned();
    if !(40..=64).contains(&tree_id.len()) || !tree_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HostError::Vcs(format!(
            "shadow git write-tree returned invalid tree ID: {tree_id}"
        )));
    }

    if tmp_index.is_file() {
        let _ = std::fs::rename(&tmp_index, &store_index);
    }
    Ok(tree_id)
}

fn paths_in_tree(
    repo: &ResolvedRepo,
    tree_id: &str,
    rel_paths: &[&str],
) -> HostResult<HashSet<String>> {
    let mut args = vec!["--literal-pathspecs", "ls-tree", "-z", tree_id, "--"];
    args.extend(rel_paths.iter().copied());
    let raw = run_shadow_git(repo, None, None, &args)?;
    let mut present = HashSet::new();
    for entry in raw.split('\0') {
        if entry.is_empty() {
            continue;
        }
        if let Some((_, path)) = entry.split_once('\t') {
            present.insert(path.to_owned());
        }
    }
    Ok(present)
}

fn check_ignored(worktree: &Path, paths: &[String]) -> HostResult<HashSet<String>> {
    if paths.is_empty() {
        return Ok(HashSet::new());
    }
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let stdin_data = join_nul_paths(&refs);
    let mut child = Command::new("git")
        .args(GIT_BASE_ARGS)
        .current_dir(worktree)
        .args(["check-ignore", "--no-index", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| HostError::Vcs(format!("failed to run git check-ignore: {err}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&stdin_data);
    }
    let output = child
        .wait_with_output()
        .map_err(|err| HostError::Vcs(format!("failed waiting on git check-ignore: {err}")))?;
    let code = output.status.code().unwrap_or(1);
    if code != 0 && code != 1 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(HostError::Vcs(format!(
            "git check-ignore failed (exit {code}): {}",
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(split_nul_paths(&stdout).into_iter().collect())
}

fn run_shadow_git(
    repo: &ResolvedRepo,
    index_file: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
    args: &[&str],
) -> HostResult<String> {
    let mut cmd = Command::new("git");
    cmd.args(GIT_BASE_ARGS)
        .arg("--git-dir")
        .arg(&repo.shadow_dir)
        .arg("--work-tree")
        .arg(&repo.worktree)
        .args(args)
        .current_dir(&repo.worktree)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(idx) = index_file {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| HostError::Vcs(format!("failed to spawn shadow git: {err}")))?;
    if let Some(bytes) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(bytes);
    }
    let output = child
        .wait_with_output()
        .map_err(|err| HostError::Vcs(format!("failed waiting on shadow git: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(HostError::Vcs(format!(
            "shadow git {:?} failed: {}",
            args.first().copied().unwrap_or_default(),
            stderr.trim()
        )));
    }
    let mut bytes = output.stdout;
    if bytes.len() > MAX_TOTAL_PATCH_BYTES {
        bytes.truncate(MAX_TOTAL_PATCH_BYTES);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn split_nul_paths(raw: &str) -> Vec<String> {
    raw.split('\0')
        .filter(|entry| !entry.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn join_nul_paths(paths: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
    }
    out
}

fn parse_name_status(raw: &str) -> Vec<(String, FileChangeStatus)> {
    let tokens: Vec<&str> = raw.split('\0').filter(|t| !t.is_empty()).collect();
    let mut out = Vec::new();
    let mut idx = 0;
    while idx + 1 < tokens.len() {
        let code = tokens[idx];
        let file = tokens[idx + 1];
        let status = if code.starts_with('A') {
            FileChangeStatus::Added
        } else if code.starts_with('D') {
            FileChangeStatus::Deleted
        } else {
            FileChangeStatus::Modified
        };
        out.push((file.to_owned(), status));
        idx += 2;
    }
    out
}

fn parse_numstat(raw: &str) -> HashMap<String, (bool, u64, u64)> {
    let mut out = HashMap::new();
    for entry in raw.split('\0') {
        if entry.is_empty() {
            continue;
        }
        let mut parts = entry.splitn(3, '\t');
        let (Some(adds), Some(dels), Some(file)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if adds == "-" || dels == "-" {
            out.insert(file.to_owned(), (true, 0, 0));
        } else {
            let a = adds.parse::<u64>().unwrap_or(0);
            let d = dels.parse::<u64>().unwrap_or(0);
            out.insert(file.to_owned(), (false, a, d));
        }
    }
    out
}

fn split_patches_by_file(
    patch_raw: &str,
    entries: &[(String, FileChangeStatus)],
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if patch_raw.is_empty() {
        return out;
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in patch_raw.split_inclusive('\n') {
        if line.starts_with("diff --git ") && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    for (idx, chunk) in chunks.into_iter().enumerate() {
        if let Some((file, _)) = entries.get(idx) {
            out.insert(file.clone(), chunk);
        }
    }
    out
}

fn empty_patch(file: &str) -> String {
    format!("diff --git a/{file} b/{file}\n")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn init_git_workspace(dir: &Path) {
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success());
        Command::new("git")
            .args(["config", "user.email", "test@pigu.local"])
            .current_dir(dir)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Pigu Test"])
            .current_dir(dir)
            .status()
            .unwrap();
    }

    #[test]
    fn non_git_directory_returns_none_without_touching_disk() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        let work = dir.path().join("plain");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("note.txt"), "hello").unwrap();

        let store = SnapshotStore::new(data_dir);
        assert_eq!(store.capture("proj_plain", &work).unwrap(), None);
    }

    #[test]
    fn captures_diffs_restores_and_redoes_modified_added_and_deleted_files() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_workspace(&repo);

        std::fs::write(repo.join(".gitignore"), "ignored.log\n").unwrap();
        std::fs::write(repo.join("keep.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("delete_me.txt"), "bye\n").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "initial"])
            .current_dir(&repo)
            .status()
            .unwrap();

        let store = SnapshotStore::new(data_dir);
        let t0 = store.capture("proj_1", &repo).unwrap().unwrap();

        // Turn 1 mutates workspace: modify keep.txt, create new.txt, delete delete_me.txt, write ignored.log
        std::fs::write(repo.join("keep.txt"), "v2\n").unwrap();
        std::fs::write(repo.join("new.txt"), "created\n").unwrap();
        std::fs::remove_file(repo.join("delete_me.txt")).unwrap();
        std::fs::write(repo.join("ignored.log"), "secret\n").unwrap();

        let t1 = store.capture("proj_1", &repo).unwrap().unwrap();
        assert_ne!(t0, t1);

        let changed = store.changed_files("proj_1", &repo, &t0, &t1).unwrap();
        assert!(changed.contains(&"keep.txt".to_owned()));
        assert!(changed.contains(&"new.txt".to_owned()));
        assert!(changed.contains(&"delete_me.txt".to_owned()));
        assert!(!changed.contains(&"ignored.log".to_owned()));

        // Restore all changed files back to t0 (simulating revert stage)
        let mut to_restore = BTreeMap::new();
        for file in &changed {
            to_restore.insert(file.clone(), t0.clone());
        }
        store.restore_files("proj_1", &repo, &to_restore).unwrap();

        assert_eq!(
            std::fs::read_to_string(repo.join("keep.txt")).unwrap(),
            "v1\n"
        );
        assert!(!repo.join("new.txt").exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("delete_me.txt")).unwrap(),
            "bye\n"
        );
        // Ignored files must stay untouched!
        assert_eq!(
            std::fs::read_to_string(repo.join("ignored.log")).unwrap(),
            "secret\n"
        );

        let after_restore = store.capture("proj_1", &repo).unwrap().unwrap();
        let diffs = store
            .diff_trees("proj_1", &repo, &t1, &after_restore, &changed)
            .unwrap();
        assert_eq!(diffs.len(), 3);

        // Redo back to t1 (simulating revert clear)
        let mut to_redo = BTreeMap::new();
        for file in &changed {
            to_redo.insert(file.clone(), t1.clone());
        }
        store.restore_files("proj_1", &repo, &to_redo).unwrap();

        assert_eq!(
            std::fs::read_to_string(repo.join("keep.txt")).unwrap(),
            "v2\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("new.txt")).unwrap(),
            "created\n"
        );
        assert!(!repo.join("delete_me.txt").exists());
    }

    #[test]
    fn rejects_path_traversal_and_dot_git_restore() {
        assert!(validate_relative_path("../escape.txt").is_err());
        assert!(validate_relative_path(".git/config").is_err());
        assert!(validate_relative_path("/etc/passwd").is_err());
        assert!(validate_relative_path("src/main.rs").is_ok());
    }
}
