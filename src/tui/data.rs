use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use globset::{Glob, GlobSet, GlobSetBuilder};

use crate::config::{LoadedConfig, normalize_rel_string, tag_matches, to_cwd_rel};
use crate::document::Frontmatter;
use crate::graph::WorkspaceCatalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Unchanged,
    Modified,
    Added,
    Deleted,
}

impl ChangeKind {
    pub fn is_changed(self) -> bool {
        !matches!(self, Self::Unchanged)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Unchanged => " ",
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Unchanged => None,
            Self::Modified => Some("modified"),
            Self::Added => Some("added"),
            Self::Deleted => Some("deleted"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TuiDoc {
    pub rel_path: String,
    pub display_path: String,
    pub short_title: String,
    pub disambiguator: Option<String>,
    pub description: String,
    pub tags: Vec<String>,
    pub mtime: SystemTime,
    pub status: ChangeKind,
    pub old_source: String,
    pub new_source: String,
}

#[derive(Debug, Clone)]
pub struct TuiTag {
    pub name: String,
    pub description: String,
    pub doc_count: usize,
    pub changed_count: usize,
}

#[derive(Debug, Clone)]
pub enum TabKind {
    All,
    Tags,
    Tag(String),
}

#[derive(Debug, Clone)]
pub struct TabEntry {
    pub kind: TabKind,
    pub title: String,
    pub has_changes: bool,
    pub doc_indices: Vec<usize>,
}

pub struct TuiDataset {
    pub base_label: Option<String>,
    pub docs: Vec<TuiDoc>,
    pub tags: Vec<TuiTag>,
    pub tabs: Vec<TabEntry>,
    pub config_display_path: String,
    pub config_status: ChangeKind,
    pub config_old_source: String,
    pub config_new_source: String,
    pub total_changed_docs: usize,
}

struct GitBaseline {
    label: String,
    config_source: Option<String>,
    docs: BTreeMap<String, String>,
}

impl TuiDataset {
    pub fn load(loaded: &LoadedConfig, cwd: &Path, base_rev: &str) -> Result<Self> {
        let ws = WorkspaceCatalog::build(loaded.clone())?;
        let include_set = compile_globs(&loaded.config.include)?;
        let exclude_set = compile_globs(&loaded.config.exclude)?;

        let baseline = load_git_baseline(
            &loaded.root_dir,
            &loaded.config_path,
            &include_set,
            &exclude_set,
            base_rev,
        );

        let config_display_path = to_cwd_rel(&loaded.config_path, cwd);
        let config_new_source =
            normalize_lf(&fs::read_to_string(&loaded.config_path).unwrap_or_default());
        let (config_old_source, config_status) = match &baseline {
            Some(base) => match &base.config_source {
                Some(old) if old == &config_new_source => {
                    (config_new_source.clone(), ChangeKind::Unchanged)
                }
                Some(old) => (old.clone(), ChangeKind::Modified),
                None => (String::new(), ChangeKind::Added),
            },
            None => (config_new_source.clone(), ChangeKind::Unchanged),
        };

        let mut current_map: BTreeMap<String, (&crate::graph::DocNode, String, SystemTime)> =
            BTreeMap::new();
        for node in ws.governed_nodes() {
            let abs = loaded.root_dir.join(&node.rel_path);
            let raw = normalize_lf(&fs::read_to_string(&abs).unwrap_or_default());
            let mtime = fs::metadata(&abs)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            current_map.insert(node.rel_path.clone(), (node, raw, mtime));
        }

        let mut all_paths: BTreeMap<String, ()> = BTreeMap::new();
        for k in current_map.keys() {
            all_paths.insert(k.clone(), ());
        }
        if let Some(base) = &baseline {
            for k in base.docs.keys() {
                all_paths.insert(k.clone(), ());
            }
        }

        let now = SystemTime::now();
        let mut docs = Vec::with_capacity(all_paths.len());

        for rel_path in all_paths.keys() {
            let abs_doc = loaded.root_dir.join(rel_path);
            let display_path = to_cwd_rel(&abs_doc, cwd);

            match (
                current_map.get(rel_path),
                baseline.as_ref().and_then(|b| b.docs.get(rel_path)),
            ) {
                (Some((node, new_src, mtime)), Some(old_src)) => {
                    let status = if old_src == new_src {
                        ChangeKind::Unchanged
                    } else {
                        ChangeKind::Modified
                    };
                    let (description, tags) = extract_meta(node.frontmatter.as_ref());
                    docs.push(TuiDoc {
                        rel_path: rel_path.clone(),
                        display_path,
                        short_title: file_stem_title(rel_path),
                        disambiguator: None,
                        description,
                        tags,
                        mtime: *mtime,
                        status,
                        old_source: old_src.clone(),
                        new_source: new_src.clone(),
                    });
                }
                (Some((node, new_src, mtime)), None) => {
                    let (status, old_source) = if baseline.is_some() {
                        (ChangeKind::Added, String::new())
                    } else {
                        (ChangeKind::Unchanged, new_src.clone())
                    };
                    let (description, tags) = extract_meta(node.frontmatter.as_ref());
                    docs.push(TuiDoc {
                        rel_path: rel_path.clone(),
                        display_path,
                        short_title: file_stem_title(rel_path),
                        disambiguator: None,
                        description,
                        tags,
                        mtime: *mtime,
                        status,
                        old_source,
                        new_source: new_src.clone(),
                    });
                }
                (None, Some(old_src)) => {
                    let parsed_old_fm = parse_frontmatter_best_effort(old_src);
                    let (description, tags) = extract_meta(parsed_old_fm.as_ref());
                    docs.push(TuiDoc {
                        rel_path: rel_path.clone(),
                        display_path,
                        short_title: file_stem_title(rel_path),
                        disambiguator: None,
                        description,
                        tags,
                        mtime: now,
                        status: ChangeKind::Deleted,
                        old_source: old_src.clone(),
                        new_source: String::new(),
                    });
                }
                (None, None) => {}
            }
        }

        // Only populate `disambiguator` when two or more documents share the same `short_title`.
        let mut title_counts: BTreeMap<String, usize> = BTreeMap::new();
        for doc in &docs {
            *title_counts.entry(doc.short_title.clone()).or_insert(0) += 1;
        }
        for doc in &mut docs {
            if title_counts.get(&doc.short_title).copied().unwrap_or(0) > 1 {
                doc.disambiguator = parent_folder_name(&doc.rel_path);
            }
        }

        let total_changed_docs = docs.iter().filter(|d| d.status.is_changed()).count();

        // Tab 0: All documents sorted by modification time (newest first).
        let mut all_indices: Vec<usize> = (0..docs.len()).collect();
        all_indices.sort_by(|&a, &b| {
            docs[b]
                .mtime
                .cmp(&docs[a].mtime)
                .then_with(|| docs[a].rel_path.cmp(&docs[b].rel_path))
        });

        let mut tabs = Vec::with_capacity(2 + loaded.config.tags.len());
        tabs.push(TabEntry {
            kind: TabKind::All,
            title: "All".to_string(),
            has_changes: total_changed_docs > 0,
            doc_indices: all_indices,
        });

        tabs.push(TabEntry {
            kind: TabKind::Tags,
            title: "Tags".to_string(),
            has_changes: config_status.is_changed(),
            doc_indices: Vec::new(),
        });

        let mut tags = Vec::with_capacity(loaded.config.tags.len());
        for (tag_name, tag_desc) in &loaded.config.tags {
            let matching: Vec<usize> = (0..docs.len())
                .filter(|&i| docs[i].tags.iter().any(|t| tag_matches(t, tag_name)))
                .collect();
            let changed_count = matching
                .iter()
                .filter(|&&i| docs[i].status.is_changed())
                .count();

            tags.push(TuiTag {
                name: tag_name.clone(),
                description: normalize_ws(tag_desc),
                doc_count: matching.len(),
                changed_count,
            });

            tabs.push(TabEntry {
                kind: TabKind::Tag(tag_name.clone()),
                title: tag_name.clone(),
                has_changes: changed_count > 0,
                doc_indices: matching,
            });
        }

        Ok(Self {
            base_label: baseline.map(|b| b.label),
            docs,
            tags,
            tabs,
            config_display_path,
            config_status,
            config_old_source,
            config_new_source,
            total_changed_docs,
        })
    }
}

fn extract_meta(fm: Option<&Frontmatter>) -> (String, Vec<String>) {
    match fm {
        Some(f) => (normalize_ws(&f.description), f.tags.clone()),
        None => ("(missing or invalid frontmatter)".to_string(), Vec::new()),
    }
}

fn parse_frontmatter_best_effort(source: &str) -> Option<Frontmatter> {
    let ast = markdown::to_mdast(source, &crate::document::markdown_parse_options()).ok()?;
    let markdown::mdast::Node::Root(root) = ast else {
        return None;
    };
    if let Some(markdown::mdast::Node::Yaml(yaml)) = root.children.first() {
        serde_saphyr::from_str::<Frontmatter>(&yaml.value).ok()
    } else {
        None
    }
}

fn load_git_baseline(
    root_dir: &Path,
    config_path: &Path,
    include_set: &GlobSet,
    exclude_set: &GlobSet,
    base_rev: &str,
) -> Option<GitBaseline> {
    let repo = git2::Repository::discover(root_dir).ok()?;
    let workdir_raw = repo.workdir()?;
    let workdir = fs::canonicalize(workdir_raw).unwrap_or_else(|_| workdir_raw.to_path_buf());

    let root_prefix = root_dir.strip_prefix(&workdir).ok()?;
    let config_in_git = config_path
        .strip_prefix(&workdir)
        .ok()
        .and_then(path_to_slash);

    let obj = repo.revparse_single(base_rev).ok()?;
    let commit = obj.peel_to_commit().ok()?;
    let short_hash = commit.id().to_string().chars().take(7).collect::<String>();
    let label = format!("{base_rev} ({short_hash})");
    let tree = commit.tree().ok()?;

    let mut config_source = None;
    let mut docs = BTreeMap::new();

    let _ = tree.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
        if entry.kind() != Some(git2::ObjectType::Blob) {
            return git2::TreeWalkResult::Ok;
        }
        let Ok(name) = entry.name() else {
            return git2::TreeWalkResult::Ok;
        };
        let git_rel = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}{name}")
        };

        if config_in_git.as_deref() == Some(git_rel.as_str()) {
            if let Ok(obj) = entry.to_object(&repo)
                && let Some(blob) = obj.as_blob()
                && let Ok(text) = std::str::from_utf8(blob.content())
            {
                config_source = Some(normalize_lf(text));
            }
            return git2::TreeWalkResult::Ok;
        }

        let git_rel_path = Path::new(&git_rel);
        let Ok(rel_to_root) = git_rel_path.strip_prefix(root_prefix) else {
            return git2::TreeWalkResult::Ok;
        };
        let Some(rel_str) = path_to_slash(rel_to_root) else {
            return git2::TreeWalkResult::Ok;
        };

        if !exclude_set.is_match(&rel_str)
            && include_set.is_match(&rel_str)
            && let Ok(obj) = entry.to_object(&repo)
            && let Some(blob) = obj.as_blob()
            && let Ok(text) = std::str::from_utf8(blob.content())
        {
            docs.insert(rel_str, normalize_lf(text));
        }

        git2::TreeWalkResult::Ok
    });

    Some(GitBaseline {
        label,
        config_source,
        docs,
    })
}

fn path_to_slash(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in path.components() {
        parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn compile_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        builder.add(Glob::new(&normalize_rel_string(p))?);
    }
    Ok(builder.build()?)
}

fn normalize_lf(s: &str) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        s.to_string()
    }
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn file_stem_title(rel_path: &str) -> String {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path);
    file_name
        .strip_suffix(".md")
        .unwrap_or(file_name)
        .to_string()
}

fn parent_folder_name(rel_path: &str) -> Option<String> {
    Path::new(rel_path)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(ToString::to_string)
}
