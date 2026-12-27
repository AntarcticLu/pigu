//! Location-scoped filesystem browsing, confined reading, `.gitignore`-aware fuzzy search, and writes.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use ignore::WalkBuilder;
use pigu_schema::fs::{FsEntry, FsEntryType, FsFindInput, FsWriteResult};

use crate::error::{HostError, HostResult};

const MAX_FIND_SCAN_FILES: usize = 100_000;
const PROTECTED_HOME_DIRS: &[&str] = &[
    "Library",
    "Applications",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "Trash",
    ".Trash",
];

/// Metadata for a validated, location-confined regular file ready for HTTP streaming.
#[derive(Debug, Clone)]
pub struct ResolvedFile {
    /// Canonical filesystem path on disk.
    pub real_path: PathBuf,
    /// Detected MIME type string.
    pub mime: String,
    /// File length in bytes.
    pub size: u64,
    /// Last modification timestamp when available.
    pub mtime: Option<SystemTime>,
}

/// Strips Windows extended-length verbatim path prefixes (`\\?\`, `\\?\UNC\`, `//?/`, `//?/UNC/`).
#[must_use]
pub fn strip_windows_verbatim_str(raw: &str) -> String {
    if let Some(unc) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        return format!(r"\\{unc}");
    }
    if let Some(unc) = raw
        .strip_prefix("//?/UNC/")
        .or_else(|| raw.strip_prefix("//?/unc/"))
    {
        return format!("//{unc}");
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return rest.to_owned();
    }
    if let Some(rest) = raw.strip_prefix("//?/") {
        return rest.to_owned();
    }
    raw.to_owned()
}

/// Strips Windows extended-length verbatim prefixes from a [`PathBuf`].
#[must_use]
pub fn strip_windows_verbatim_path(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.starts_with("//?/") {
        PathBuf::from(strip_windows_verbatim_str(&raw))
    } else {
        path
    }
}

/// Canonicalizes `path` and strips any Windows verbatim `\\?\` prefix so paths remain compatible
/// with Git, shells, project hashing, and cross-platform UI comparisons.
pub fn canonicalize_clean(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(strip_windows_verbatim_path)
}

/// Resolves the active user's home directory safely across Unix and Windows (`USERPROFILE` first
/// on Windows so Git Bash / MSYS POSIX `HOME` values do not break native path operations).
#[must_use]
pub fn resolve_user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(strip_windows_verbatim_path(PathBuf::from(profile)));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(strip_windows_verbatim_path(PathBuf::from(combined)));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir() || !p.to_string_lossy().starts_with('/'))
            .map(strip_windows_verbatim_path)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
    }
}

/// Validates that `location_dir` exists and is a readable directory, returning its canonical path.
pub fn resolve_location_root(location_dir: &Path) -> HostResult<PathBuf> {
    let real = canonicalize_clean(location_dir).map_err(|_| HostError::LocationNotFound {
        directory: location_dir.display().to_string(),
    })?;
    let meta = std::fs::metadata(&real).map_err(|_| HostError::LocationNotFound {
        directory: location_dir.display().to_string(),
    })?;
    if !meta.is_dir() {
        return Err(HostError::LocationNotFound {
            directory: location_dir.display().to_string(),
        });
    }
    Ok(real)
}

/// Resolves a relative file path inside `location_dir`, enforcing strict symlink-aware confinement.
pub fn resolve_confined_file(location_dir: &Path, relative_path: &str) -> HostResult<ResolvedFile> {
    if relative_path.contains('\0') {
        return Err(HostError::NotFound {
            path: relative_path.to_owned(),
        });
    }
    let root = resolve_location_root(location_dir)?;
    let candidate = normalize_lexical(&root.join(relative_path));
    if !candidate.starts_with(&root) {
        return Err(HostError::NotFound {
            path: relative_path.to_owned(),
        });
    }

    let real = canonicalize_clean(&candidate).map_err(|_| HostError::NotFound {
        path: relative_path.to_owned(),
    })?;
    if !real.starts_with(&root) {
        return Err(HostError::NotFound {
            path: relative_path.to_owned(),
        });
    }

    let meta = std::fs::metadata(&real).map_err(|_| HostError::NotFound {
        path: relative_path.to_owned(),
    })?;
    if !meta.is_file() {
        return Err(HostError::NotFound {
            path: relative_path.to_owned(),
        });
    }

    let mime = guess_mime(&real);
    Ok(ResolvedFile {
        real_path: real,
        mime,
        size: meta.len(),
        mtime: meta.modified().ok(),
    })
}

/// Lists direct children of `sub_path` (relative to `location_dir` or absolute).
/// Entry paths are returned relative to `location_dir`, with directories sorted before files.
pub fn list_directory(location_dir: &Path, sub_path: Option<&str>) -> HostResult<Vec<FsEntry>> {
    let base = resolve_location_root(location_dir)?;
    let requested = sub_path.unwrap_or(".");
    let target = normalize_lexical(&base.join(requested));
    let meta = std::fs::metadata(&target).map_err(|_| HostError::NotFound {
        path: requested.to_owned(),
    })?;
    if !meta.is_dir() {
        return Err(HostError::NotFound {
            path: requested.to_owned(),
        });
    }

    let read_dir = std::fs::read_dir(&target).map_err(|_| HostError::NotFound {
        path: requested.to_owned(),
    })?;

    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let Ok(file_type) = item.file_type() else {
            continue;
        };
        let kind = if file_type.is_dir() {
            FsEntryType::Directory
        } else if file_type.is_file() {
            FsEntryType::File
        } else if file_type.is_symlink() {
            match std::fs::metadata(item.path()) {
                Ok(m) if m.is_dir() => FsEntryType::Directory,
                Ok(m) if m.is_file() => FsEntryType::File,
                _ => continue,
            }
        } else {
            continue;
        };

        let abs = target.join(item.file_name());
        let mut rel = relative_path_string(&base, &abs);
        if kind == FsEntryType::Directory && !rel.ends_with('/') {
            rel.push('/');
        }
        entries.push(FsEntry { path: rel, kind });
    }

    entries.sort_by(|a, b| match (a.kind, b.kind) {
        (FsEntryType::Directory, FsEntryType::File) => std::cmp::Ordering::Less,
        (FsEntryType::File, FsEntryType::Directory) => std::cmp::Ordering::Greater,
        _ => a
            .path
            .to_lowercase()
            .cmp(&b.path.to_lowercase())
            .then_with(|| a.path.cmp(&b.path)),
    });

    Ok(entries)
}

/// Recursively searches files and directories under `location_dir` respecting `.gitignore`.
pub fn find_entries(location_dir: &Path, input: &FsFindInput) -> HostResult<Vec<FsEntry>> {
    let root = resolve_location_root(location_dir)?;
    let limit = input.limit.unwrap_or(50).clamp(1, 500);
    let query = input.query.trim();
    let query_lower = query.to_lowercase();
    let is_home = is_home_directory(&root);

    let mut builder = WalkBuilder::new(&root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .max_depth(Some(24));

    let root_for_filter = root.clone();
    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        let name = entry.file_name().to_string_lossy();
        if name == ".git" || name == ".hg" || name == ".svn" {
            return false;
        }
        if is_home
            && entry.depth() == 1
            && entry.path().parent() == Some(root_for_filter.as_path())
            && PROTECTED_HOME_DIRS
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&name))
        {
            return false;
        }
        true
    });

    let mut scored: Vec<(i64, FsEntry)> = Vec::new();
    let mut seen_count = 0_usize;

    for result in builder.build() {
        let Ok(entry) = result else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        seen_count += 1;
        if seen_count > MAX_FIND_SCAN_FILES {
            break;
        }

        let Some(ft) = entry.file_type() else {
            continue;
        };
        let kind = if ft.is_dir() {
            FsEntryType::Directory
        } else if ft.is_file() {
            FsEntryType::File
        } else {
            continue;
        };

        if let Some(wanted) = input.kind
            && wanted != kind
        {
            continue;
        }

        let Ok(stripped) = entry.path().strip_prefix(&root) else {
            continue;
        };
        let mut rel = path_to_slash_string(stripped);
        if rel.is_empty() {
            continue;
        }
        if kind == FsEntryType::Directory && !rel.ends_with('/') {
            rel.push('/');
        }

        let score = if query_lower.is_empty() {
            0
        } else if let Some(s) = fuzzy_score(&rel, &query_lower) {
            s
        } else {
            continue;
        };

        scored.push((score, FsEntry { path: rel, kind }));
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.path.len().cmp(&b.1.path.len()))
            .then_with(|| a.1.path.cmp(&b.1.path))
    });
    scored.truncate(limit);

    Ok(scored.into_iter().map(|(_, entry)| entry).collect())
}

/// Writes raw bytes to an absolute path or one relative to `location_dir`, creating parent directories.
pub fn write_file(
    location_dir: &Path,
    target_path: &str,
    data: &[u8],
) -> HostResult<FsWriteResult> {
    let base = resolve_location_root(location_dir)?;
    let target = normalize_lexical(&base.join(target_path));
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&target, data)?;
    Ok(FsWriteResult {
        path: target.display().to_string(),
    })
}

fn guess_mime(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if let Some(ext_str) = ext.as_deref() {
        match ext_str {
            "ts" | "tsx" | "mts" | "cts" => return "text/typescript; charset=utf-8".into(),
            "rs" | "toml" | "yaml" | "yml" | "md" | "mdx" | "sh" | "zsh" | "bash" | "py" | "go"
            | "java" | "kt" | "swift" | "c" | "h" | "cpp" | "hpp" | "sql" | "env" | "gitignore"
            | "lock" => return "text/plain; charset=utf-8".into(),
            "json" | "jsonc" => return "application/json; charset=utf-8".into(),
            _ => {}
        }
    }
    let guessed = mime_guess::from_path(path).first_or_octet_stream();
    if guessed.type_() == "text" {
        format!("{guessed}; charset=utf-8")
    } else {
        guessed.to_string()
    }
}

fn fuzzy_score(candidate: &str, query_lower: &str) -> Option<i64> {
    let cand_lower = candidate.to_lowercase();
    let trimmed_cand = cand_lower.trim_end_matches('/');
    let basename = trimmed_cand.rsplit('/').next().unwrap_or(trimmed_cand);

    if trimmed_cand == query_lower || basename == query_lower {
        return Some(10_000 - i64::try_from(candidate.len()).unwrap_or(0));
    }
    if let Some(pos) = basename.find(query_lower) {
        let bonus = if pos == 0 { 5_000 } else { 3_500 };
        return Some(bonus - i64::try_from(pos * 10 + candidate.len()).unwrap_or(0));
    }
    if let Some(pos) = cand_lower.find(query_lower) {
        return Some(2_000 - i64::try_from(pos * 5 + candidate.len()).unwrap_or(0));
    }

    // Subsequence match with consecutive + word-boundary bonuses.
    let cand_chars: Vec<char> = cand_lower.chars().collect();
    let query_chars: Vec<char> = query_lower.chars().collect();
    let mut qi = 0_usize;
    let mut score: i64 = 100;
    let mut prev_match: Option<usize> = None;

    for (ci, &ch) in cand_chars.iter().enumerate() {
        if qi < query_chars.len() && ch == query_chars[qi] {
            if prev_match == Some(ci.saturating_sub(1)) {
                score += 25;
            }
            if ci == 0 || matches!(cand_chars[ci - 1], '/' | '_' | '-' | '.' | ' ') {
                score += 30;
            }
            prev_match = Some(ci);
            qi += 1;
        }
    }

    if qi == query_chars.len() {
        Some(score - i64::try_from(cand_chars.len()).unwrap_or(0))
    } else {
        None
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn relative_path_string(base: &Path, target: &Path) -> String {
    if let Ok(stripped) = target.strip_prefix(base) {
        let s = path_to_slash_string(stripped);
        return if s.is_empty() { ".".into() } else { s };
    }
    // Compute relative path with `..` segments when navigating outside `base`.
    let base_parts: Vec<Component<'_>> = base.components().collect();
    let target_parts: Vec<Component<'_>> = target.components().collect();
    let common = base_parts
        .iter()
        .zip(target_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = Vec::new();
    for _ in common..base_parts.len() {
        rel.push("..".to_owned());
    }
    for part in &target_parts[common..] {
        if let Component::Normal(os) = part {
            rel.push(os.to_string_lossy().into_owned());
        }
    }
    if rel.is_empty() {
        ".".into()
    } else {
        rel.join("/")
    }
}

fn path_to_slash_string(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn is_home_directory(path: &Path) -> bool {
    resolve_user_home_dir()
        .and_then(|h| canonicalize_clean(&h).ok())
        .is_some_and(|home| home == path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn list_sorts_directories_first_with_trailing_slash() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(dir.path().join("README.md"), "# hi").unwrap();

        let entries = list_directory(dir.path(), None).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, "src/");
        assert_eq!(entries[0].kind, FsEntryType::Directory);
        assert_eq!(entries[1].path, "Cargo.toml");
        assert_eq!(entries[2].path, "README.md");
    }

    #[test]
    fn confined_read_rejects_path_traversal() {
        let outer = TempDir::new().unwrap();
        let inner = outer.path().join("workspace");
        std::fs::create_dir(&inner).unwrap();
        std::fs::write(outer.path().join("secret.txt"), "nope").unwrap();
        std::fs::write(inner.join("ok.txt"), "hello").unwrap();

        assert!(resolve_confined_file(&inner, "../secret.txt").is_err());
        let ok = resolve_confined_file(&inner, "ok.txt").unwrap();
        assert_eq!(ok.size, 5);
    }

    #[test]
    fn find_respects_query_and_type_filter() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("crates/pigu-server/src")).unwrap();
        std::fs::write(dir.path().join("crates/pigu-server/src/router.rs"), "").unwrap();
        std::fs::write(dir.path().join("crates/pigu-server/src/main.rs"), "").unwrap();

        let matches = find_entries(
            dir.path(),
            &FsFindInput {
                query: "router".into(),
                kind: Some(FsEntryType::File),
                limit: Some(10),
            },
        )
        .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, "crates/pigu-server/src/router.rs");
    }
}
