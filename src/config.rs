use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use indexmap::IndexMap;
use serde::Deserialize;

pub const CONFIG_FILE_NAME: &str = "mdoracle.yaml";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub check: Vec<String>,
    pub tags: IndexMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub root_dir: PathBuf,
    pub config_path: PathBuf,
    pub config: Config,
}

impl LoadedConfig {
    pub fn load(explicit: Option<&Path>, cwd: &Path) -> Result<Self> {
        let config_path = match explicit {
            Some(path) => resolve_explicit_config(path, cwd)?,
            None => discover_config(cwd)?,
        };
        let raw = fs::read_to_string(&config_path)
            .with_context(|| format!("failed to read {}", config_path.display()))?;
        let config: Config = serde_saphyr::from_str(&raw)
            .with_context(|| format!("invalid configuration in {}", config_path.display()))?;

        validate_config(&config, &config_path)?;

        let root_dir = config_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        Ok(Self {
            root_dir,
            config_path,
            config,
        })
    }
}

fn validate_config(config: &Config, config_path: &Path) -> Result<()> {
    if config.include.is_empty() {
        bail!(
            "{}: 'include' must contain at least one glob pattern",
            config_path.display()
        );
    }
    if config.tags.is_empty() {
        bail!(
            "{}: 'tags' must define at least one tag",
            config_path.display()
        );
    }
    for (tag, desc) in &config.tags {
        if !is_valid_tag(tag) {
            bail!(
                "{}: invalid tag name '{}'; tags must be lowercase identifiers ([a-z0-9-]+) with at most one '/' sub-tag separator (parent/child)",
                config_path.display(),
                tag
            );
        }
        if let Some((parent, _)) = tag.split_once('/')
            && !config.tags.contains_key(parent)
        {
            bail!(
                "{}: sub-tag '{}' requires top-level tag '{}' to be defined in 'tags'",
                config_path.display(),
                tag,
                parent
            );
        }
        if desc.trim().is_empty() {
            bail!(
                "{}: tag '{}' must have a non-empty description",
                config_path.display(),
                tag
            );
        }
    }
    Ok(())
}

pub fn is_valid_tag_segment(seg: &str) -> bool {
    if seg.is_empty() || seg.starts_with('-') || seg.ends_with('-') || seg.contains("--") {
        return false;
    }
    seg.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn is_valid_tag(tag: &str) -> bool {
    match tag.split_once('/') {
        Some((parent, child)) => is_valid_tag_segment(parent) && is_valid_tag_segment(child),
        None => is_valid_tag_segment(tag),
    }
}

pub fn tag_matches(doc_tag: &str, query_tag: &str) -> bool {
    if doc_tag == query_tag {
        return true;
    }
    if !query_tag.contains('/')
        && let Some((parent, _)) = doc_tag.split_once('/')
    {
        return parent == query_tag;
    }
    false
}

fn resolve_explicit_config(path: &Path, cwd: &Path) -> Result<PathBuf> {
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let candidate = if candidate.is_dir() {
        candidate.join(CONFIG_FILE_NAME)
    } else {
        candidate
    };
    if !candidate.is_file() {
        bail!("configuration file not found at {}", candidate.display());
    }
    fs::canonicalize(&candidate)
        .with_context(|| format!("failed to canonicalize {}", candidate.display()))
}

fn discover_config(start: &Path) -> Result<PathBuf> {
    let start_dir = fs::canonicalize(start)
        .with_context(|| format!("failed to resolve working directory {}", start.display()))?;
    for ancestor in start_dir.ancestors() {
        let candidate = ancestor.join(CONFIG_FILE_NAME);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!(
        "could not find {} in {} or any parent directory",
        CONFIG_FILE_NAME,
        start_dir.display()
    )
}

pub fn normalize_rel_string(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    replaced
        .trim_start_matches("./")
        .trim_matches('/')
        .to_string()
}

pub fn to_repo_rel(path: &Path, root_dir: &Path) -> Option<String> {
    let stripped = path.strip_prefix(root_dir).ok()?;
    let mut parts = Vec::new();
    for component in stripped.components() {
        parts.push(component.as_os_str().to_string_lossy().into_owned());
    }
    Some(parts.join("/"))
}

pub fn to_cwd_rel(abs_path: &Path, cwd: &Path) -> String {
    let diff = pathdiff::diff_paths(abs_path, cwd).unwrap_or_else(|| abs_path.to_path_buf());
    let mut parts = Vec::new();
    for component in diff.components() {
        parts.push(component.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}
