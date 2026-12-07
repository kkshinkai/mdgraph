use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use indexmap::IndexSet;
use walkdir::{DirEntry, WalkDir};

use crate::config::{LoadedConfig, normalize_rel_string, to_repo_rel};
use crate::document::{
    Diagnostic, Frontmatter, ResolvedLink, SourcePoint, parse_headings_only, parse_markdown_file,
};

const IGNORED_DIRS: &[&str] = &[".git", "node_modules", "target", "dist"];

#[derive(Debug, Clone)]
pub struct DocNode {
    pub rel_path: String,
    pub governed: bool,
    pub frontmatter: Option<Frontmatter>,
    pub headings: IndexSet<String>,
    pub links: Vec<ResolvedLink>,
}

pub struct WorkspaceCatalog {
    pub loaded: LoadedConfig,
    pub nodes: Vec<DocNode>,
    pub checked_link_count: usize,
    pub diagnostics: Vec<Diagnostic>,
}

impl WorkspaceCatalog {
    pub fn build(loaded: LoadedConfig) -> Result<Self> {
        let include_set = compile_globs(&loaded.config.include, "include")?;
        let exclude_set = compile_globs(&loaded.config.exclude, "exclude")?;
        let check_set = compile_globs(&loaded.config.check, "check")?;

        // Map repo-relative path -> governed (true for include, false for check-only).
        let mut discovered: BTreeMap<String, bool> = BTreeMap::new();
        let mut diagnostics = Vec::new();

        for entry in WalkDir::new(&loaded.root_dir)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| should_descend(e, &loaded.root_dir))
        {
            let entry = entry.with_context(|| {
                format!("error walking directory {}", loaded.root_dir.display())
            })?;
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(rel) = to_repo_rel(entry.path(), &loaded.root_dir) else {
                continue;
            };
            if exclude_set.is_match(&rel) {
                continue;
            }
            if include_set.is_match(&rel) {
                discovered.insert(rel, true);
            } else if check_set.is_match(&rel) {
                discovered.entry(rel).or_insert(false);
            }
        }

        let mut nodes = Vec::with_capacity(discovered.len());
        let mut path_to_pos = HashMap::with_capacity(discovered.len());

        for (rel_path, governed) in discovered {
            let abs_path = loaded.root_dir.join(&rel_path);
            let source = fs::read_to_string(&abs_path)
                .with_context(|| format!("failed to read {}", abs_path.display()))?;
            let parsed = parse_markdown_file(
                &rel_path,
                &abs_path,
                &loaded.root_dir,
                &source,
                governed,
                &mut diagnostics,
            );
            let pos = nodes.len();
            path_to_pos.insert(rel_path.clone(), pos);
            nodes.push(DocNode {
                rel_path,
                governed,
                frontmatter: parsed.frontmatter,
                headings: parsed.headings,
                links: parsed.links,
            });
        }

        validate_frontmatter(&loaded, &nodes, &mut diagnostics);
        let checked_link_count = validate_links(&loaded, &nodes, &path_to_pos, &mut diagnostics)?;

        diagnostics.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then(a.line.cmp(&b.line))
                .then(a.column.cmp(&b.column))
                .then(a.message.cmp(&b.message))
        });

        Ok(Self {
            loaded,
            nodes,
            checked_link_count,
            diagnostics,
        })
    }

    pub fn governed_nodes(&self) -> impl Iterator<Item = &DocNode> {
        self.nodes.iter().filter(|n| n.governed)
    }
}

fn should_descend(entry: &DirEntry, root_dir: &Path) -> bool {
    if entry.path() == root_dir || !entry.file_type().is_dir() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    !IGNORED_DIRS.contains(&name.as_ref())
}

fn compile_globs(patterns: &[String], field_name: &str) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let normalized = normalize_rel_string(pattern);
        let glob = Glob::new(&normalized)
            .with_context(|| format!("invalid glob pattern '{}' in {}", pattern, field_name))?;
        builder.add(glob);
    }
    builder
        .build()
        .with_context(|| format!("failed to build glob set for {}", field_name))
}

fn validate_frontmatter(
    loaded: &LoadedConfig,
    nodes: &[DocNode],
    diagnostics: &mut Vec<Diagnostic>,
) {
    let allowed: Vec<&str> = loaded.config.tags.keys().map(String::as_str).collect();

    for node in nodes {
        if !node.governed {
            continue;
        }
        let Some(fm) = &node.frontmatter else {
            continue;
        };

        let point = SourcePoint::default();
        if fm.description.trim().is_empty() {
            diagnostics.push(Diagnostic::new(
                &node.rel_path,
                point,
                "frontmatter 'description' must not be empty",
            ));
        }

        if fm.tags.is_empty() {
            diagnostics.push(Diagnostic::new(
                &node.rel_path,
                point,
                "frontmatter 'tags' must contain at least one tag",
            ));
            continue;
        }

        let mut seen_tags = HashSet::new();
        for tag in &fm.tags {
            let trimmed = tag.trim();
            if !seen_tags.insert(trimmed) {
                diagnostics.push(Diagnostic::new(
                    &node.rel_path,
                    point,
                    format!("duplicate tag '{tag}' in frontmatter"),
                ));
                continue;
            }
            if !loaded.config.tags.contains_key(trimmed) {
                diagnostics.push(Diagnostic::new(
                    &node.rel_path,
                    point,
                    format!(
                        "unknown tag '{}'; allowed tags: {}",
                        tag,
                        allowed.join(", ")
                    ),
                ));
            }
        }

        for tag in &fm.tags {
            let trimmed = tag.trim();
            if let Some((parent, _)) = trimmed.split_once('/')
                && seen_tags.contains(parent)
            {
                diagnostics.push(Diagnostic::new(
                    &node.rel_path,
                    point,
                    format!(
                        "redundant parent tag '{parent}' alongside sub-tag '{trimmed}' in frontmatter"
                    ),
                ));
            }
        }
    }
}

fn validate_links(
    loaded: &LoadedConfig,
    nodes: &[DocNode],
    path_to_pos: &HashMap<String, usize>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<usize> {
    let mut external_md_headings: HashMap<String, IndexSet<String>> = HashMap::new();
    let mut file_line_counts: HashMap<String, usize> = HashMap::new();
    let mut checked_links = 0usize;

    for node in nodes {
        for link in &node.links {
            checked_links += 1;

            if let Some(&target_pos) = path_to_pos.get(&link.target_rel_path) {
                if let Some(frag) = &link.fragment
                    && !frag.is_empty()
                    && !nodes[target_pos].headings.contains(frag)
                {
                    diagnostics.push(Diagnostic::new(
                        &node.rel_path,
                        link.point,
                        format!(
                            "missing heading anchor '#{}' in {}",
                            frag, link.target_rel_path
                        ),
                    ));
                }
                continue;
            }

            let abs_target = loaded.root_dir.join(&link.target_rel_path);
            if !abs_target.exists() {
                diagnostics.push(Diagnostic::new(
                    &node.rel_path,
                    link.point,
                    format!("target file not found: '{}'", link.target_rel_path),
                ));
                continue;
            }
            if abs_target.is_dir() {
                diagnostics.push(Diagnostic::new(
                    &node.rel_path,
                    link.point,
                    format!(
                        "link points to directory '{}'; link to an explicit file instead",
                        link.target_rel_path
                    ),
                ));
                continue;
            }

            if let Some(frag) = &link.fragment
                && !frag.is_empty()
            {
                if link.target_rel_path.ends_with(".md") {
                    let headings = if let Some(cached) =
                        external_md_headings.get(&link.target_rel_path)
                    {
                        cached
                    } else {
                        let content = fs::read_to_string(&abs_target)
                            .with_context(|| format!("failed to read {}", abs_target.display()))?;
                        let parsed = parse_headings_only(&content);
                        external_md_headings.insert(link.target_rel_path.clone(), parsed);
                        external_md_headings.get(&link.target_rel_path).unwrap()
                    };
                    if !headings.contains(frag) {
                        diagnostics.push(Diagnostic::new(
                            &node.rel_path,
                            link.point,
                            format!(
                                "missing heading anchor '#{}' in {}",
                                frag, link.target_rel_path
                            ),
                        ));
                    }
                } else if let Some((start_line, end_line)) = parse_line_fragment(frag)
                    && let Ok(content) = fs::read_to_string(&abs_target)
                {
                    let total = *file_line_counts
                        .entry(link.target_rel_path.clone())
                        .or_insert_with(|| content.lines().count().max(1));
                    if start_line == 0 || end_line < start_line || end_line > total {
                        diagnostics.push(Diagnostic::new(
                            &node.rel_path,
                            link.point,
                            format!(
                                "line anchor '#{}' out of range for {} ({} lines)",
                                frag, link.target_rel_path, total
                            ),
                        ));
                    }
                }
            }
        }
    }

    Ok(checked_links)
}

fn parse_line_fragment(frag: &str) -> Option<(usize, usize)> {
    let rest = frag.strip_prefix('L')?;
    if let Some((start_s, end_s)) = rest.split_once("-L") {
        let start = start_s.parse::<usize>().ok()?;
        let end = end_s.parse::<usize>().ok()?;
        Some((start, end))
    } else {
        let line = rest.parse::<usize>().ok()?;
        Some((line, line))
    }
}
