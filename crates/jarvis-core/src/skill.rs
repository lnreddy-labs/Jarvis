use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize)]
struct SkillFrontmatter {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, rename = "allowed-tools")]
    allowed_tools: Vec<String>,
    #[serde(default, rename = "user-invocable")]
    user_invocable: Option<bool>,
    #[serde(default, rename = "disable-model-invocation")]
    disable_model_invocation: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub path: String,
    pub source_dir: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    pub user_invocable: bool,
    pub disable_model_invocation: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillDiscoveryResult {
    pub skills: Vec<SkillSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// Parse YAML frontmatter from a `SKILL.md` document.
/// Matches Copilot SDK semantics: a `SKILL.md` without a leading `---` frontmatter block is skipped.
fn parse_skill_frontmatter(raw: &str) -> Result<SkillFrontmatter, String> {
    let normalized = raw.replace("\r\n", "\n");
    let rest = normalized
        .strip_prefix("---\n")
        .ok_or_else(|| "missing YAML frontmatter (`---`)".to_string())?;
    let end = rest
        .find("\n---")
        .ok_or_else(|| "missing closing YAML frontmatter delimiter (`---`)".to_string())?;
    let yaml_block = &rest[..end];
    serde_yaml::from_str::<SkillFrontmatter>(yaml_block)
        .map_err(|err| format!("invalid YAML frontmatter: {err}"))
}

fn scan_skill_dir(
    root: &Path,
    current: &Path,
    disabled_lower: &HashSet<String>,
    seen_lower: &mut HashSet<String>,
    out: &mut SkillDiscoveryResult,
) {
    let candidate = current.join("SKILL.md");
    if candidate.is_file() {
        let dir_fallback_name = current
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skill")
            .trim()
            .to_string();
        match fs::read_to_string(&candidate) {
            Ok(raw) => match parse_skill_frontmatter(&raw) {
                Ok(fm) => {
                    let name = fm
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or(dir_fallback_name);
                    let key = name.to_ascii_lowercase();
                    if !seen_lower.insert(key.clone()) {
                        out.warnings.push(format!(
                            "duplicate skill `{name}` at {} (skipped)",
                            candidate.display()
                        ));
                        return;
                    }
                    let enabled = !disabled_lower.contains(&key);
                    out.skills.push(SkillSummary {
                        name,
                        description: fm.description.unwrap_or_default().trim().to_string(),
                        path: candidate.to_string_lossy().to_string(),
                        source_dir: root.to_string_lossy().to_string(),
                        enabled,
                        allowed_tools: fm
                            .allowed_tools
                            .into_iter()
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty())
                            .collect(),
                        user_invocable: fm.user_invocable.unwrap_or(true),
                        disable_model_invocation: fm.disable_model_invocation.unwrap_or(false),
                    });
                }
                Err(reason) => {
                    out.warnings
                        .push(format!("skipped {}: {reason}", candidate.display()));
                }
            },
            Err(err) => {
                out.errors
                    .push(format!("failed reading {}: {err}", candidate.display()));
            }
        }
        // Per Copilot SDK rules: do not descend into a directory that already holds a SKILL.md.
        return;
    }

    let entries = match fs::read_dir(current) {
        Ok(rd) => rd,
        Err(err) => {
            out.errors
                .push(format!("failed reading {}: {err}", current.display()));
            return;
        }
    };

    let mut subdirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| !name.starts_with('.'))
        })
        .collect();
    subdirs.sort();

    for subdir in subdirs {
        scan_skill_dir(root, &subdir, disabled_lower, seen_lower, out);
    }
}

/// Discover `SKILL.md` files recursively under each configured skill directory,
/// following Copilot SDK discovery rules (topmost `SKILL.md` per branch, skipping `.`-prefixed dirs).
pub fn discover_skills_from_dirs(
    dirs: &[PathBuf],
    disabled_skills: &[String],
) -> SkillDiscoveryResult {
    let disabled_lower: HashSet<String> = disabled_skills
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let mut seen_lower = HashSet::new();
    let mut result = SkillDiscoveryResult::default();

    for dir in dirs {
        if !dir.exists() || !dir.is_dir() {
            continue;
        }
        scan_skill_dir(dir, dir, &disabled_lower, &mut seen_lower, &mut result);
    }

    result.skills.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("jarvis-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn discovers_topmost_skills_skips_hidden_and_respects_disabled() {
        let root = make_temp_dir("skills-test");

        // Standard skill
        let review_dir = root.join("code-review");
        fs::create_dir_all(review_dir.join("nested-ignored")).unwrap();
        fs::write(
            review_dir.join("SKILL.md"),
            "---\nname: code-review\ndescription: Reviews code thoroughly\nallowed-tools:\n  - view\n---\n# Review\n",
        )
        .unwrap();
        // Nested SKILL.md inside an existing skill folder must NOT be discovered as a separate skill
        fs::write(
            review_dir.join("nested-ignored").join("SKILL.md"),
            "---\nname: nested-skill\ndescription: Should be ignored\n---\n# Nested\n",
        )
        .unwrap();

        // Category-grouped skill with omitted name (falls back to directory name)
        let cat_dir = root.join("testing").join("coverage");
        fs::create_dir_all(&cat_dir).unwrap();
        fs::write(
            cat_dir.join("SKILL.md"),
            "---\ndescription: Checks coverage\n---\n# Coverage\n",
        )
        .unwrap();

        // Hidden directory must be skipped
        let hidden = root.join(".hidden").join("secret");
        fs::create_dir_all(&hidden).unwrap();
        fs::write(
            hidden.join("SKILL.md"),
            "---\nname: hidden-skill\ndescription: Hidden\n---\n",
        )
        .unwrap();

        // Missing frontmatter must be skipped with a warning
        let bad = root.join("no-frontmatter");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("SKILL.md"), "# No frontmatter\n").unwrap();

        let res = discover_skills_from_dirs(
            std::slice::from_ref(&root),
            &["coverage".to_string()],
        );
        let _ = fs::remove_dir_all(&root);

        assert_eq!(res.skills.len(), 2);
        assert_eq!(res.skills[0].name, "code-review");
        assert_eq!(res.skills[0].description, "Reviews code thoroughly");
        assert!(res.skills[0].enabled);
        assert_eq!(res.skills[0].allowed_tools, vec!["view"]);

        assert_eq!(res.skills[1].name, "coverage");
        assert!(!res.skills[1].enabled);

        assert_eq!(res.warnings.len(), 1);
        assert!(res.warnings[0].contains("missing YAML frontmatter"));
        assert!(res.errors.is_empty());
    }
}
