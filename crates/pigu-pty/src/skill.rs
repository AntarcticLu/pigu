//! Pure Rust skill discovery scanning local project directories and global agent skill roots.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use pigu_schema::skill::SkillInfo;

use crate::error::HostResult;

const MAX_SCAN_DEPTH: usize = 6;
const BUILTIN_P3_PLUGIN_DEV_SKILL: &str = include_str!("p3_plugin_dev.md");
const IGNORED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    ".git",
    ".hg",
    ".svn",
];

/// Configuration roots used when discovering skills.
#[derive(Debug, Clone)]
pub struct SkillDiscoveryConfig {
    /// User home directory.
    pub home_dir: PathBuf,
    /// Primary Pigu config directory (`~/.config/pigu`).
    pub config_dir: PathBuf,
}

/// Discovers all skills visible from `location_dir` (built-in, global, plugin-bundled, and project roots).
pub fn discover_skills(
    location_dir: &Path,
    config: &SkillDiscoveryConfig,
) -> HostResult<Vec<SkillInfo>> {
    let mut by_id: BTreeMap<String, SkillInfo> = BTreeMap::new();

    // Seed Pigu built-in skills first (lowest precedence so global/project overrides win by ID).
    if let Some(skill) = parse_builtin_skill("p3-plugin-dev", BUILTIN_P3_PLUGIN_DEV_SKILL) {
        by_id.insert(skill.id.clone(), skill);
    }

    let roots = collect_skill_roots(location_dir, config);

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let resolved_root = crate::fs::canonicalize_clean(&root).unwrap_or(root);
        for file_path in scan_skill_files(&resolved_root) {
            let Ok(raw) = std::fs::read_to_string(&file_path) else {
                continue;
            };
            if let Some(skill) = parse_skill_file(&resolved_root, &file_path, &raw) {
                by_id.insert(skill.id.clone(), skill);
            }
        }
    }

    Ok(by_id.into_values().collect())
}

fn collect_skill_roots(location_dir: &Path, config: &SkillDiscoveryConfig) -> Vec<PathBuf> {
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |dir: PathBuf| {
        let key = crate::fs::canonicalize_clean(&dir).unwrap_or_else(|_| dir.clone());
        if seen.insert(key) {
            ordered.push(dir);
        }
    };

    // Global skill roots (lower precedence so project-local skills can override by ID).
    let home = &config.home_dir;
    for dir in [
        config.config_dir.join("skills"),
        config.config_dir.join("skill"),
        home.join(".config").join("opencode").join("skills"),
        home.join(".config").join("opencode").join("skill"),
        home.join(".pigu").join("skills"),
        home.join(".agents").join("skills"),
        home.join(".claude").join("skills"),
        home.join(".codex").join("skills"),
        home.join(".codex").join("skills").join(".system"),
        home.join(".cursor").join("skills"),
        home.join(".pi").join("skills"),
        home.join(".pi").join("agent").join("skills"),
        home.join(".gemini").join("skills"),
        home.join(".gemini").join("config").join("skills"),
        home.join(".gemini").join("antigravity").join("skills"),
        home.join(".gemini")
            .join("antigravity")
            .join("builtin")
            .join("skills"),
        home.join(".gemini").join("antigravity-cli").join("skills"),
        home.join(".gemini")
            .join("antigravity-cli")
            .join("builtin")
            .join("skills"),
    ] {
        push(dir);
    }

    // Installed P3 plugin skill bundles (`~/.config/pigu/plugins/<plugin>/skills`).
    let p3_plugins_dir = config.config_dir.join("plugins");
    if let Ok(entries) = std::fs::read_dir(&p3_plugins_dir) {
        let mut plugin_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        plugin_dirs.sort();
        for plugin_dir in plugin_dirs {
            push(plugin_dir.join("skills"));
            push(plugin_dir.join("skill"));
        }
    }

    // Installed Antigravity plugin skill bundles (`~/.gemini/config/plugins/<plugin>/skills`).
    let gemini_plugins_dir = home.join(".gemini").join("config").join("plugins");
    if let Ok(entries) = std::fs::read_dir(&gemini_plugins_dir) {
        let mut plugin_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        plugin_dirs.sort();
        for plugin_dir in plugin_dirs {
            push(plugin_dir.join("skills"));
            push(plugin_dir.join("skill"));
        }
    }

    // Ancestor project skill directories (outermost -> innermost so closest directory wins).
    let mut ancestors = Vec::new();
    let canonical_home = crate::fs::canonicalize_clean(home).unwrap_or_else(|_| home.clone());
    let mut cursor = crate::fs::canonicalize_clean(location_dir).ok();
    while let Some(dir) = cursor {
        if dir == canonical_home {
            break;
        }
        let has_vcs = dir.join(".git").exists() || dir.join(".hg").exists();
        ancestors.push(dir.clone());
        if has_vcs {
            break;
        }
        cursor = dir.parent().map(Path::to_path_buf);
    }
    ancestors.reverse();

    for ancestor in ancestors {
        for rel in [
            [".pigu", "skill"],
            [".pigu", "skills"],
            [".opencode", "skill"],
            [".opencode", "skills"],
            [".claude", "skills"],
            [".agents", "skills"],
        ] {
            push(ancestor.join(rel[0]).join(rel[1]));
        }
    }

    ordered
}

fn scan_skill_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((root.to_path_buf(), 0_usize));

    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(String, PathBuf, bool, bool)> = Vec::new();
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || IGNORED_DIRS.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            children.push((name, path, meta.is_file(), meta.is_dir()));
        }

        if let Some((_, skill_path, _, _)) = children
            .iter()
            .find(|(name, _, is_file, _)| *is_file && name == "SKILL.md")
        {
            files.push(skill_path.clone());
            continue;
        }

        if depth == 0 {
            for (name, path, is_file, _) in &children {
                if *is_file
                    && Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                {
                    files.push(path.clone());
                }
            }
        }

        if depth < MAX_SCAN_DEPTH {
            for (_, path, _, is_dir) in children {
                if is_dir {
                    queue.push_back((path, depth + 1));
                }
            }
        }
    }

    files.sort();
    files
}

fn parse_builtin_skill(id: &str, raw: &str) -> Option<SkillInfo> {
    let (frontmatter, body) = split_frontmatter(raw)?;
    let parsed = parse_simple_yaml_frontmatter(frontmatter);
    let name = parsed.name.unwrap_or_else(|| id.to_owned());
    let autoinvoke = parsed.explicit_autoinvoke.or_else(|| {
        parsed
            .disable_model_invocation
            .and_then(|d| d.then_some(false))
    });

    Some(SkillInfo {
        id: id.to_owned(),
        name,
        description: parsed.description,
        autoinvoke,
        path: format!("builtin://{id}/SKILL.md"),
        content: body.to_owned(),
    })
}

fn parse_skill_file(root: &Path, file_path: &Path, raw: &str) -> Option<SkillInfo> {
    let (frontmatter, body) = split_frontmatter(raw)?;
    let parsed = parse_simple_yaml_frontmatter(frontmatter);

    let file_name = file_path.file_name()?.to_str()?;
    let parent = file_path.parent()?;
    let id = if parent == root && file_name != "SKILL.md" {
        file_path.file_stem()?.to_str()?.to_owned()
    } else {
        parent.file_name()?.to_str()?.to_owned()
    };
    if id.is_empty() {
        return None;
    }

    let name = parsed.name.unwrap_or_else(|| id.clone());
    let autoinvoke = parsed.explicit_autoinvoke.or_else(|| {
        parsed
            .disable_model_invocation
            .and_then(|d| d.then_some(false))
    });

    Some(SkillInfo {
        id,
        name,
        description: parsed.description,
        autoinvoke,
        path: file_path.display().to_string(),
        content: body.to_owned(),
    })
}

fn split_frontmatter(raw: &str) -> Option<(&str, &str)> {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let rest = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))?;

    let mut offset = 0_usize;
    for line in rest.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']);
        if stripped == "---" {
            let fm = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return Some((fm, body));
        }
        offset += line.len();
    }
    None
}

#[derive(Default)]
struct SkillFrontmatter {
    name: Option<String>,
    description: Option<String>,
    explicit_autoinvoke: Option<bool>,
    disable_model_invocation: Option<bool>,
}

fn parse_simple_yaml_frontmatter(fm: &str) -> SkillFrontmatter {
    let mut out = SkillFrontmatter::default();
    let lines: Vec<&str> = fm.lines().collect();
    let mut idx = 0_usize;
    let mut in_metadata = false;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            in_metadata = false;
        }

        if let Some((raw_key, raw_val)) = trimmed.split_once(':') {
            let key = raw_key.trim().trim_matches(['"', '\'']);
            let val = raw_val.trim();

            if indent == 0 && key == "metadata" && val.is_empty() {
                in_metadata = true;
                idx += 1;
                continue;
            }

            let resolved_val = if matches!(val, ">" | ">-" | "|" | "|-") {
                let folded = val.starts_with('>');
                let mut block = Vec::new();
                idx += 1;
                while idx < lines.len() {
                    let next = lines[idx];
                    let next_indent = next.len() - next.trim_start_matches(' ').len();
                    if !next.trim().is_empty() && next_indent <= indent {
                        break;
                    }
                    block.push(next.trim());
                    idx += 1;
                }
                if folded {
                    block
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                } else {
                    block.join("\n").trim().to_owned()
                }
            } else {
                idx += 1;
                unquote_yaml_scalar(val)
            };

            if indent == 0 {
                match key {
                    "name" if !resolved_val.is_empty() => out.name = Some(resolved_val),
                    "description" if !resolved_val.is_empty() => {
                        out.description = Some(resolved_val);
                    }
                    "disable-model-invocation" => {
                        out.disable_model_invocation = parse_bool_scalar(&resolved_val);
                    }
                    _ => {}
                }
            } else if in_metadata && matches!(key, "pigu/autoinvoke" | "opencode/autoinvoke") {
                out.explicit_autoinvoke = parse_bool_scalar(&resolved_val);
            }
        } else {
            idx += 1;
        }
    }

    out
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
    }
    trimmed.to_owned()
}

fn parse_bool_scalar(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn discovers_project_and_global_skills_with_folded_description() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let config_dir = home.join(".config/pigu");
        let project = dir.path().join("repo");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir_all(project.join(".agents/skills/rust-engineering")).unwrap();
        std::fs::create_dir_all(home.join(".agents/skills/global-helper")).unwrap();

        std::fs::write(
            project.join(".agents/skills/rust-engineering/SKILL.md"),
            "---\nname: rust-engineering\ndescription: >-\n  Strict Rust standards\n  for Pigu.\n---\n# Body\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".agents/skills/global-helper/SKILL.md"),
            "---\nname: Global Helper\ndescription: \"Helps globally\"\ndisable-model-invocation: true\n---\nHello\n",
        )
        .unwrap();

        let skills = discover_skills(
            &project,
            &SkillDiscoveryConfig {
                home_dir: home,
                config_dir,
            },
        )
        .unwrap();

        assert_eq!(skills.len(), 3);
        let p3_dev = skills.iter().find(|s| s.id == "p3-plugin-dev").unwrap();
        assert_eq!(p3_dev.path, "builtin://p3-plugin-dev/SKILL.md");
        assert!(p3_dev.content.contains("@pigu/plugin/gui"));

        let global = skills.iter().find(|s| s.id == "global-helper").unwrap();
        assert_eq!(global.name, "Global Helper");
        assert_eq!(global.description.as_deref(), Some("Helps globally"));
        assert_eq!(global.autoinvoke, Some(false));

        let rust = skills.iter().find(|s| s.id == "rust-engineering").unwrap();
        assert_eq!(
            rust.description.as_deref(),
            Some("Strict Rust standards for Pigu.")
        );
        assert!(rust.content.contains("# Body"));
    }

    #[test]
    fn discovers_antigravity_cli_builtin_and_gemini_plugin_skills() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let config_dir = home.join(".config/pigu");
        let project = dir.path().join("repo");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli/builtin/skills/automation"))
            .unwrap();
        std::fs::create_dir_all(
            home.join(".gemini/config/plugins/chrome-devtools-plugin/skills/a11y-debugging"),
        )
        .unwrap();

        std::fs::write(
            home.join(".gemini/antigravity-cli/builtin/skills/automation/SKILL.md"),
            "---\nname: automation\ndescription: Scheduled tasks\n---\nBody\n",
        )
        .unwrap();
        std::fs::write(
            home.join(
                ".gemini/config/plugins/chrome-devtools-plugin/skills/a11y-debugging/SKILL.md",
            ),
            "---\nname: a11y-debugging\ndescription: Accessibility debugging\n---\nBody\n",
        )
        .unwrap();

        let skills = discover_skills(
            &project,
            &SkillDiscoveryConfig {
                home_dir: home,
                config_dir,
            },
        )
        .unwrap();

        assert!(skills.iter().any(|s| s.id == "automation"));
        assert!(skills.iter().any(|s| s.id == "a11y-debugging"));
    }

    #[test]
    fn discovers_p3_plugin_bundled_skills() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let config_dir = home.join(".config/pigu");
        let project = dir.path().join("repo");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(config_dir.join("plugins/acme.notes/skills/note-summary")).unwrap();
        std::fs::write(
            config_dir.join("plugins/acme.notes/skills/note-summary/SKILL.md"),
            "---\nname: note-summary\ndescription: Summarize Acme notes\n---\nUse Acme Notes.\n",
        )
        .unwrap();

        let skills = discover_skills(
            &project,
            &SkillDiscoveryConfig {
                home_dir: home,
                config_dir,
            },
        )
        .unwrap();

        assert!(skills.iter().any(|s| s.id == "p3-plugin-dev"));
        assert!(skills.iter().any(|s| s.id == "note-summary"));
    }
}
