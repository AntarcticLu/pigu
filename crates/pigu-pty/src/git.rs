//! Native Git VCS inspection (branch, base, status, unified diff) and worktree management.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pigu_schema::vcs::{
    FileChangeStatus, FileDiffInfo, VcsBase, VcsBaseSource, VcsBranch, VcsFileStatus, VcsInfo,
    VcsMode, VcsUntracked,
};

use crate::error::{HostError, HostResult};

const MAX_PATCH_BYTES: usize = 10_000_000;
const MAX_TOTAL_PATCH_BYTES: usize = 10_000_000;
const DEFAULT_CONTEXT_LINES: u32 = 2_147_483_647;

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

/// Options controlling `vcs_diff`.
#[derive(Debug, Clone, Default)]
pub struct DiffOptions {
    /// Optional explicit base branch/ref override.
    pub base: Option<String>,
    /// Unified diff context lines (`None` = full file context).
    pub context: Option<u32>,
    /// Untracked file vs folder mode.
    pub untracked: Option<VcsUntracked>,
}

/// Discovered worktree entry from `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWorktreeEntry {
    /// Canonical checkout directory.
    pub directory: PathBuf,
    /// True for the primary checkout, false for linked worktrees.
    pub is_main: bool,
}

/// Walks up from `dir` looking for a `.git` marker, returning the repository root if found.
#[must_use]
pub fn find_git_root(dir: &Path) -> Option<PathBuf> {
    let mut current = crate::fs::canonicalize_clean(dir).ok()?;
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// Initializes a new Git repository in `dir`.
pub fn init_repo(dir: &Path) -> HostResult<()> {
    if !dir.is_dir() {
        return Err(HostError::InvalidInput {
            message: "Project directory does not exist".into(),
            kind: None,
            field: Some("location".into()),
        });
    }
    if find_git_root(dir).is_some() {
        return Err(HostError::Conflict {
            message: "Project already has version control".into(),
            resource: Some(dir.display().to_string()),
        });
    }
    let out = run_git(dir, &["init"])?;
    if !out.success {
        return Err(HostError::Unavailable {
            service: "git".into(),
            message: "Git initialization failed".into(),
        });
    }
    Ok(())
}

/// Returns current and default branch metadata for `dir`.
pub fn vcs_info(dir: &Path) -> HostResult<VcsInfo> {
    if find_git_root(dir).is_none() {
        return Ok(VcsInfo {
            provider: None,
            branch: VcsBranch::default(),
        });
    }
    let current = current_branch(dir);
    let default = default_branch(dir).map(|(name, _)| name);
    Ok(VcsInfo {
        provider: Some("git".into()),
        branch: VcsBranch { current, default },
    })
}

/// Infers a local review base from branch creation reflog or repository default branch.
pub fn vcs_base(dir: &Path) -> HostResult<Option<VcsBase>> {
    if find_git_root(dir).is_none() || !has_head(dir) {
        return Ok(None);
    }
    let Some(current) = current_branch(dir) else {
        return Err(HostError::Vcs("Choose a review base".into()));
    };

    let ref_target = format!("refs/heads/{current}");
    let reflog = run_git_text(
        dir,
        &[
            "reflog",
            "show",
            "--max-count=256",
            "--format=%H%x00%gs",
            &ref_target,
        ],
    );
    let entries: Vec<(&str, &str)> = reflog
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .collect();
    let renamed = entries
        .iter()
        .any(|(_, msg)| msg.starts_with("Branch: renamed "));
    if !renamed
        && let Some((commit, msg)) = entries
            .iter()
            .find(|(_, msg)| msg.starts_with("branch: Created from "))
        && let Some(origin) = msg.strip_prefix("branch: Created from ")
        && let Some((name, full_ref)) = named_ref(dir, origin.trim())
        && name != current
        && is_ancestor(dir, commit, "HEAD")
        && is_ancestor(dir, commit, &full_ref)
    {
        return Ok(Some(VcsBase {
            name,
            git_ref: full_ref,
            source: VcsBaseSource::Reflog,
        }));
    }

    let Some((default_name, default_ref)) = default_branch(dir) else {
        return Err(HostError::Vcs("Choose a review base".into()));
    };
    if current != default_name {
        return Err(HostError::Vcs("Choose a review base".into()));
    }
    let Some((_, full_ref)) = named_ref(dir, &default_ref) else {
        return Err(HostError::Vcs(
            "The default review base is unavailable".into(),
        ));
    };
    Ok(Some(VcsBase {
        name: default_name,
        git_ref: full_ref,
        source: VcsBaseSource::Default,
    }))
}

/// Lists local and remote branches matching optional substring `search`, capped to `limit`.
pub fn vcs_branches(
    dir: &Path,
    search: Option<&str>,
    limit: Option<usize>,
) -> HostResult<Vec<String>> {
    if find_git_root(dir).is_none() {
        return Ok(Vec::new());
    }
    let cap = limit.unwrap_or(50).min(100);
    let search_lower = search
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let output = run_git_text(
        dir,
        &[
            "for-each-ref",
            "--sort=refname",
            "--sort=-committerdate",
            "--format=%(refname:lstrip=2)",
            "refs/heads",
            "refs/remotes",
        ],
    );

    let branches = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.ends_with("/HEAD"))
        .filter(|line| {
            search_lower
                .as_ref()
                .is_none_or(|needle| line.to_lowercase().contains(needle))
        })
        .take(cap)
        .map(str::to_owned)
        .collect();
    Ok(branches)
}

/// Lists uncommitted working-copy file changes with addition/deletion line counts.
pub fn vcs_status(dir: &Path) -> HostResult<Vec<VcsFileStatus>> {
    let Some(worktree) = find_git_root(dir) else {
        return Ok(Vec::new());
    };
    let head = has_head(dir).then_some("HEAD");
    let mut items = status_items(dir, "all");
    let stats = head.map_or_else(HashMap::new, |r| diff_numstat(dir, r, None));

    items.sort_by(|a, b| a.file.cmp(&b.file));
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let (additions, deletions) = if let Some(&(a, d)) = stats.get(&item.file) {
            (a, d)
        } else if item.status == FileChangeStatus::Added {
            (count_untracked_lines(&worktree, &item.file), 0)
        } else {
            (0, 0)
        };
        out.push(VcsFileStatus {
            file: item.file,
            additions,
            deletions,
            status: item.status,
        });
    }
    Ok(out)
}

/// Produces unified patches for `working`, `branch`, or `committed` review modes.
pub fn vcs_diff(dir: &Path, mode: VcsMode, options: &DiffOptions) -> HostResult<Vec<FileDiffInfo>> {
    let Some(worktree) = find_git_root(dir) else {
        return Ok(Vec::new());
    };
    let ctx_lines = options.context.unwrap_or(DEFAULT_CONTEXT_LINES);
    let untracked_mode = options.untracked.unwrap_or(VcsUntracked::Files);

    match mode {
        VcsMode::Working => {
            if has_head(dir) {
                diff_against_ref(dir, &worktree, "HEAD", None, ctx_lines, untracked_mode)
            } else {
                Ok(diff_without_head(dir, &worktree, untracked_mode))
            }
        }
        VcsMode::Branch | VcsMode::Committed => {
            if !has_head(dir) {
                return if mode == VcsMode::Committed {
                    Ok(Vec::new())
                } else {
                    Ok(diff_without_head(dir, &worktree, untracked_mode))
                };
            }
            let base_ref = options
                .base
                .clone()
                .or_else(|| default_branch(dir).map(|(_, r)| r));
            let Some(base) = base_ref else {
                return Err(HostError::Vcs("No review base available".into()));
            };
            let Some(merge_ref) = merge_base(dir, &base) else {
                return Err(HostError::Vcs(format!(
                    "No merge base available for {base}"
                )));
            };
            let target = (mode == VcsMode::Committed).then_some("HEAD");
            diff_against_ref(
                dir,
                &worktree,
                &merge_ref,
                target,
                ctx_lines,
                untracked_mode,
            )
        }
    }
}

/// Lists Git worktrees registered for `repo_dir`.
pub fn worktree_list(repo_dir: &Path) -> HostResult<Vec<GitWorktreeEntry>> {
    let out = run_git(repo_dir, &["worktree", "list", "--porcelain"])?;
    if !out.success {
        return Err(HostError::Worktree {
            message: format!("git worktree list failed: {}", out.stderr.trim()),
            force_required: false,
        });
    }
    let mut entries = Vec::new();
    for line in out.stdout.lines() {
        if let Some(raw_path) = line.strip_prefix("worktree ") {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let path = PathBuf::from(trimmed);
            let canonical = crate::fs::canonicalize_clean(&path).unwrap_or(path);
            let is_main = entries.is_empty();
            entries.push(GitWorktreeEntry {
                directory: canonical,
                is_main,
            });
        }
    }
    Ok(entries)
}

/// Creates a Git worktree at `target_dir` from `source_dir`, optionally checking out `branch`.
pub fn worktree_create(
    source_dir: &Path,
    target_dir: &Path,
    branch: Option<&str>,
    startup_command: Option<&str>,
) -> HostResult<PathBuf> {
    let target_str = target_dir.to_string_lossy().into_owned();
    let args: Vec<&str> = match branch.filter(|b| !b.trim().is_empty()) {
        Some(ref_name) => vec!["worktree", "add", "--detach", &target_str, ref_name],
        None => vec!["worktree", "add", "--detach", &target_str],
    };
    let out = run_git(source_dir, &args)?;
    if !out.success {
        return Err(HostError::Worktree {
            message: out.stderr.trim().to_owned(),
            force_required: false,
        });
    }
    let canonical =
        crate::fs::canonicalize_clean(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());

    if let Some(cmd_str) = startup_command.map(str::trim).filter(|s| !s.is_empty()) {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", cmd_str]);
            c
        } else {
            let mut c = Command::new("bash");
            c.args(["-lc", cmd_str]);
            c
        };
        apply_hidden_window(&mut cmd);
        let status = cmd
            .current_dir(&canonical)
            .env("PIGU_WORKTREE_BASE", source_dir)
            .env("PIGU_WORKTREE_PATH", &canonical)
            .env("OPENCODE_WORKTREE_BASE", source_dir)
            .env("OPENCODE_WORKTREE_PATH", &canonical)
            .stdin(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(HostError::Worktree {
                message: format!("Worktree startup script exited with status {status}"),
                force_required: false,
            });
        }
    }
    Ok(canonical)
}

/// Removes a linked Git worktree at `target_dir`.
pub fn worktree_remove(target_dir: &Path, force: bool) -> HostResult<()> {
    let target_str = target_dir.to_string_lossy().into_owned();
    let args: Vec<&str> = if force {
        vec!["worktree", "remove", "--force", &target_str]
    } else {
        vec!["worktree", "remove", &target_str]
    };
    let out = run_git(target_dir, &args)?;
    if !out.success {
        let lower = out.stderr.to_lowercase();
        let force_required = !force
            && (lower.contains("contains modified or untracked files")
                || lower.contains("use --force"));
        return Err(HostError::Worktree {
            message: out.stderr.trim().to_owned(),
            force_required,
        });
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct StatusItem {
    file: String,
    code: String,
    status: FileChangeStatus,
}

fn diff_without_head(
    dir: &Path,
    worktree: &Path,
    untracked_mode: VcsUntracked,
) -> Vec<FileDiffInfo> {
    let flag = match untracked_mode {
        VcsUntracked::Files => "all",
        VcsUntracked::Folders => "normal",
    };
    let mut list = status_items(dir, flag);
    list.sort_by(|a, b| a.file.cmp(&b.file));
    build_diff_rows(worktree, &list, &HashMap::new(), &HashMap::new())
}

fn diff_against_ref(
    dir: &Path,
    worktree: &Path,
    base_ref: &str,
    target: Option<&str>,
    ctx_lines: u32,
    untracked_mode: VcsUntracked,
) -> HostResult<Vec<FileDiffInfo>> {
    let mut name_args = vec![
        "diff",
        "--no-ext-diff",
        "--no-renames",
        "--name-status",
        "-z",
        base_ref,
    ];
    if let Some(t) = target {
        name_args.push(t);
    }
    name_args.extend(["--", "."]);
    let name_out = run_git(dir, &name_args)?;
    if !name_out.success {
        return Err(HostError::Vcs("Unable to list Git changes".into()));
    }
    let parts: Vec<&str> = name_out
        .stdout
        .split('\0')
        .filter(|s| !s.is_empty())
        .collect();
    let mut merged: Vec<StatusItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for pair in parts.chunks_exact(2) {
        let code = pair[0];
        let file = pair[1];
        if seen.insert(file.to_owned()) {
            merged.push(StatusItem {
                file: file.to_owned(),
                code: code.to_owned(),
                status: classify_code(code),
            });
        }
    }

    if target.is_none() {
        let flag = match untracked_mode {
            VcsUntracked::Files => "all",
            VcsUntracked::Folders => "normal",
        };
        for item in status_items(dir, flag) {
            if item.code == "??" && seen.insert(item.file.clone()) {
                merged.push(item);
            }
        }
    }

    let stats = diff_numstat(dir, base_ref, target);
    let unified_arg = format!("--unified={ctx_lines}");
    let mut patch_args = vec![
        "diff",
        "--patch",
        "--no-ext-diff",
        "--no-renames",
        &unified_arg,
        base_ref,
    ];
    if let Some(t) = target {
        patch_args.push(t);
    }
    patch_args.extend(["--", "."]);

    let patch_out = run_git_capped(dir, &patch_args, MAX_TOTAL_PATCH_BYTES)?;
    let patches = split_git_patches(&patch_out.stdout, patch_out.truncated);

    merged.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(build_diff_rows(worktree, &merged, &stats, &patches))
}

fn build_diff_rows(
    worktree: &Path,
    list: &[StatusItem],
    stats: &HashMap<String, (u64, u64)>,
    patches: &HashMap<String, String>,
) -> Vec<FileDiffInfo> {
    let mut rows = Vec::with_capacity(list.len());
    let mut total_bytes = 0_usize;
    let mut capped = false;

    for item in list {
        let (additions, deletions) = if let Some(&(a, d)) = stats.get(&item.file) {
            (a, d)
        } else if item.status == FileChangeStatus::Added {
            (count_untracked_lines(worktree, &item.file), 0)
        } else {
            (0, 0)
        };

        let raw_patch = if capped {
            empty_patch(&item.file)
        } else if let Some(batched) = patches.get(&item.file) {
            batched.clone()
        } else if item.code == "??" {
            build_untracked_patch(worktree, &item.file)
        } else {
            empty_patch(&item.file)
        };

        let final_patch = if !capped && total_bytes + raw_patch.len() <= MAX_TOTAL_PATCH_BYTES {
            total_bytes += raw_patch.len();
            if total_bytes >= MAX_TOTAL_PATCH_BYTES {
                capped = true;
            }
            raw_patch
        } else {
            capped = true;
            empty_patch(&item.file)
        };

        rows.push(FileDiffInfo {
            file: item.file.clone(),
            patch: final_patch,
            additions,
            deletions,
            status: item.status,
            more: None,
        });
    }
    rows
}

fn build_untracked_patch(worktree: &Path, rel_file: &str) -> String {
    if rel_file.ends_with('/') {
        return String::new();
    }
    let full_path = worktree.join(rel_file);
    let Ok(meta) = std::fs::symlink_metadata(&full_path) else {
        return empty_patch(rel_file);
    };
    if !meta.is_file() || meta.len() > MAX_PATCH_BYTES as u64 {
        return empty_patch(rel_file);
    }
    let Ok(bytes) = std::fs::read(&full_path) else {
        return empty_patch(rel_file);
    };
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return format!(
            "diff --git a/{rel_file} b/{rel_file}\nnew file mode 100644\nBinary files /dev/null and b/{rel_file} differ\n"
        );
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return empty_patch(rel_file);
    };
    if text.is_empty() {
        return empty_patch(rel_file);
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let trailing_newline = text.ends_with('\n');
    let line_count = if trailing_newline {
        lines.len().saturating_sub(1)
    } else {
        lines.len()
    };
    let mut out = format!(
        "diff --git a/{rel_file} b/{rel_file}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_file}\n@@ -0,0 +1,{line_count} @@\n"
    );
    for (idx, line) in lines.iter().enumerate() {
        if trailing_newline && idx + 1 == lines.len() {
            break;
        }
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if !trailing_newline {
        out.push_str("\\ No newline at end of file\n");
    }
    out
}

fn empty_patch(file: &str) -> String {
    format!(
        "Index: {file}\n===================================================================\n--- {file}\n+++ {file}\n"
    )
}

fn count_untracked_lines(worktree: &Path, rel_file: &str) -> u64 {
    if rel_file.ends_with('/') {
        return 0;
    }
    let full = worktree.join(rel_file);
    let Ok(meta) = std::fs::symlink_metadata(&full) else {
        return 0;
    };
    if !meta.is_file() || meta.len() > MAX_PATCH_BYTES as u64 {
        return 0;
    }
    let Ok(bytes) = std::fs::read(&full) else {
        return 0;
    };
    if bytes.is_empty() || bytes.iter().take(8192).any(|&b| b == 0) {
        return 0;
    }
    let total_parts = bytes.split(|&b| b == b'\n').count();
    let count = if bytes.last() == Some(&b'\n') {
        total_parts.saturating_sub(1)
    } else {
        total_parts
    };
    u64::try_from(count).unwrap_or(0)
}

fn split_git_patches(text: &str, truncated: bool) -> HashMap<String, String> {
    let mut starts = Vec::new();
    if text.starts_with("diff --git ") {
        starts.push(0);
    }
    for (idx, _) in text.match_indices("\ndiff --git ") {
        starts.push(idx + 1);
    }
    let mut chunks: Vec<&str> = starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts.get(i + 1).copied().unwrap_or(text.len());
            &text[start..end]
        })
        .collect();
    if truncated && !chunks.is_empty() {
        chunks.pop();
    }
    let mut map: HashMap<String, String> = HashMap::new();
    for chunk in chunks {
        if let Some(file) = extract_file_from_patch_chunk(chunk) {
            map.entry(file).or_default().push_str(chunk);
        }
    }
    map
}

fn extract_file_from_patch_chunk(chunk: &str) -> Option<String> {
    let mut before = None;
    for line in chunk.lines().take(12) {
        if let Some(rest) = line.strip_prefix("+++ ")
            && let Some(path) = clean_diff_path(rest)
        {
            return Some(path);
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            before = clean_diff_path(rest);
        }
    }
    if before.is_some() {
        return before;
    }
    let first = chunk.lines().next()?;
    let header = first.strip_prefix("diff --git ")?;
    let sep = header.find(" b/")?;
    clean_diff_path(&header[sep + 1..])
}

fn clean_diff_path(raw: &str) -> Option<String> {
    let token = raw.split('\t').next()?.trim();
    if token.is_empty() || token == "/dev/null" {
        return None;
    }
    let unquoted = token.trim_matches('"');
    let stripped = unquoted
        .strip_prefix("a/")
        .or_else(|| unquoted.strip_prefix("b/"))
        .unwrap_or(unquoted);
    Some(stripped.to_owned())
}

fn status_items(dir: &Path, untracked_flag: &str) -> Vec<StatusItem> {
    let untracked_arg = format!("--untracked-files={untracked_flag}");
    let out = run_git_text(
        dir,
        &[
            "status",
            "--porcelain=v1",
            &untracked_arg,
            "--no-renames",
            "-z",
            "--",
            ".",
        ],
    );
    out.split('\0')
        .filter(|entry| entry.len() > 3)
        .map(|entry| {
            let code = &entry[..2];
            let file = &entry[3..];
            StatusItem {
                file: file.to_owned(),
                code: code.to_owned(),
                status: classify_code(code),
            }
        })
        .collect()
}

fn diff_numstat(dir: &Path, base_ref: &str, target: Option<&str>) -> HashMap<String, (u64, u64)> {
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--no-renames",
        "--numstat",
        "-z",
        base_ref,
    ];
    if let Some(t) = target {
        args.push(t);
    }
    args.extend(["--", "."]);
    let text = run_git_text(dir, &args);
    let mut map = HashMap::new();
    for item in text.split('\0').filter(|s| !s.is_empty()) {
        let mut parts = item.splitn(3, '\t');
        let (Some(a), Some(d), Some(file)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if file.is_empty() {
            continue;
        }
        let add = a.parse::<u64>().unwrap_or(0);
        let del = d.parse::<u64>().unwrap_or(0);
        map.insert(file.to_owned(), (add, del));
    }
    map
}

fn classify_code(code: &str) -> FileChangeStatus {
    if code == "??" {
        return FileChangeStatus::Added;
    }
    if code.contains('U') {
        return FileChangeStatus::Modified;
    }
    if code.contains('A') && !code.contains('D') {
        return FileChangeStatus::Added;
    }
    if code.contains('D') && !code.contains('A') {
        return FileChangeStatus::Deleted;
    }
    FileChangeStatus::Modified
}

fn current_branch(dir: &Path) -> Option<String> {
    let out = run_git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
    if !out.success {
        return None;
    }
    let name = out.stdout.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn default_branch(dir: &Path) -> Option<(String, String)> {
    if let Some(remote) = primary_remote(dir) {
        let sym = format!("refs/remotes/{remote}/HEAD");
        if let Ok(out) = run_git(dir, &["symbolic-ref", &sym])
            && out.success
        {
            let full = out.stdout.trim();
            let stripped = full.strip_prefix("refs/remotes/").unwrap_or(full);
            if let Some(name) = stripped.strip_prefix(&format!("{remote}/"))
                && !name.is_empty()
            {
                return Some((name.to_owned(), stripped.to_owned()));
            }
        }
    }

    let local_refs: Vec<String> = run_git_text(
        dir,
        &["for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads"],
    )
    .lines()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .map(str::to_owned)
    .collect();

    if let Ok(cfg_out) = run_git(dir, &["config", "init.defaultBranch"])
        && cfg_out.success
    {
        let configured = cfg_out.stdout.trim();
        if !configured.is_empty() && local_refs.iter().any(|r| r == configured) {
            return Some((configured.to_owned(), configured.to_owned()));
        }
    }
    if local_refs.iter().any(|r| r == "main") {
        return Some(("main".into(), "main".into()));
    }
    if local_refs.iter().any(|r| r == "master") {
        return Some(("master".into(), "master".into()));
    }
    None
}

fn primary_remote(dir: &Path) -> Option<String> {
    let remotes: Vec<String> = run_git_text(dir, &["remote"])
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if remotes.iter().any(|r| r == "origin") {
        return Some("origin".into());
    }
    if remotes.len() == 1 {
        return remotes.into_iter().next();
    }
    if remotes.iter().any(|r| r == "upstream") {
        return Some("upstream".into());
    }
    remotes.into_iter().next()
}

fn has_head(dir: &Path) -> bool {
    run_git(dir, &["rev-parse", "--verify", "HEAD"]).is_ok_and(|o| o.success)
}

fn resolve_commit(dir: &Path, git_ref: &str) -> Option<String> {
    let expr = format!("{git_ref}^{{commit}}");
    let out = run_git(dir, &["rev-parse", "--verify", "--end-of-options", &expr]).ok()?;
    if !out.success {
        return None;
    }
    let sha = out.stdout.trim();
    (!sha.is_empty()).then(|| sha.to_owned())
}

fn merge_base(dir: &Path, base: &str) -> Option<String> {
    let commit = resolve_commit(dir, base)?;
    let out = run_git(dir, &["merge-base", &commit, "HEAD"]).ok()?;
    if !out.success {
        return None;
    }
    let sha = out.stdout.trim();
    (!sha.is_empty()).then(|| sha.to_owned())
}

fn is_ancestor(dir: &Path, commit: &str, target: &str) -> bool {
    if !(40..=64).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    run_git(dir, &["merge-base", "--is-ancestor", commit, target]).is_ok_and(|o| o.success)
}

fn named_ref(dir: &Path, input: &str) -> Option<(String, String)> {
    if input == "HEAD"
        || input.ends_with("/HEAD")
        || input
            .chars()
            .any(|c| matches!(c, '~' | '^' | ':' | '@' | '{' | '}') || c.is_whitespace())
    {
        return None;
    }
    let out = run_git(
        dir,
        &[
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--end-of-options",
            input,
        ],
    )
    .ok()?;
    if !out.success {
        return None;
    }
    let full_ref = out.stdout.trim();
    if full_ref.ends_with("/HEAD") {
        return None;
    }
    let short_name = if let Some(rest) = full_ref.strip_prefix("refs/heads/") {
        rest.to_owned()
    } else {
        let rest = full_ref.strip_prefix("refs/remotes/")?;
        rest.split_once('/')?.1.to_owned()
    };
    resolve_commit(dir, full_ref)?;
    Some((short_name, full_ref.to_owned()))
}

struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
    truncated: bool,
}

fn run_git(cwd: &Path, args: &[&str]) -> HostResult<GitOutput> {
    run_git_capped(cwd, args, MAX_TOTAL_PATCH_BYTES)
}

fn run_git_capped(cwd: &Path, args: &[&str], max_bytes: usize) -> HostResult<GitOutput> {
    let mut cmd = Command::new("git");
    apply_hidden_window(&mut cmd);
    let output = cmd
        .args(GIT_BASE_ARGS)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    let truncated = output.stdout.len() > max_bytes;
    let slice = if truncated {
        &output.stdout[..max_bytes]
    } else {
        &output.stdout
    };
    Ok(GitOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(slice).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        truncated,
    })
}

fn run_git_text(cwd: &Path, args: &[&str]) -> String {
    run_git(cwd, args).map_or_else(|_| String::new(), |o| o.stdout)
}

fn apply_hidden_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn git_ok(cwd: &Path, args: &[&str]) {
        let out = run_git(cwd, args).unwrap();
        assert!(out.success, "git {:?} failed: {}", args, out.stderr);
    }

    #[test]
    fn vcs_info_status_and_diff_work_on_fresh_repo() {
        let dir = TempDir::new().unwrap();
        init_repo(dir.path()).unwrap();
        git_ok(dir.path(), &["config", "user.name", "Pigu Test"]);
        git_ok(dir.path(), &["config", "user.email", "pigu@example.com"]);
        git_ok(dir.path(), &["checkout", "-b", "main"]);

        std::fs::write(dir.path().join("hello.txt"), "line1\nline2\n").unwrap();
        git_ok(dir.path(), &["add", "hello.txt"]);
        git_ok(dir.path(), &["commit", "-m", "initial"]);

        // Modify tracked file and add untracked file.
        std::fs::write(dir.path().join("hello.txt"), "line1\nline2-edited\nline3\n").unwrap();
        std::fs::write(dir.path().join("new.rs"), "fn main() {}\n").unwrap();

        let info = vcs_info(dir.path()).unwrap();
        assert_eq!(info.provider.as_deref(), Some("git"));
        assert_eq!(info.branch.current.as_deref(), Some("main"));
        assert_eq!(info.branch.default.as_deref(), Some("main"));

        let status = vcs_status(dir.path()).unwrap();
        assert_eq!(status.len(), 2);
        assert_eq!(status[0].file, "hello.txt");
        assert_eq!(status[0].status, FileChangeStatus::Modified);
        assert_eq!(status[1].file, "new.rs");
        assert_eq!(status[1].status, FileChangeStatus::Added);
        assert_eq!(status[1].additions, 1);

        let diff = vcs_diff(dir.path(), VcsMode::Working, &DiffOptions::default()).unwrap();
        assert_eq!(diff.len(), 2);
        assert!(diff[0].patch.contains("line2-edited"));
        assert!(diff[1].patch.contains("+fn main() {}"));

        let branches = vcs_branches(dir.path(), Some("mai"), Some(10)).unwrap();
        assert_eq!(branches, vec!["main".to_owned()]);
    }
}
