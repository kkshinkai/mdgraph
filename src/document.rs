use std::collections::HashMap;
use std::path::Path;

use github_slugger::Slugger;
use indexmap::IndexSet;
use markdown::mdast::{Definition, Node};
use markdown::unist::Position;
use markdown::{Constructs, ParseOptions};
use path_clean::PathClean;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use url::Url;

use crate::config::to_repo_rel;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frontmatter {
    pub description: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourcePoint {
    pub line: usize,
    pub column: usize,
}

impl Default for SourcePoint {
    fn default() -> Self {
        Self { line: 1, column: 1 }
    }
}

impl From<Option<&Position>> for SourcePoint {
    fn from(position: Option<&Position>) -> Self {
        match position {
            Some(pos) => Self {
                line: pos.start.line,
                column: pos.start.column,
            },
            None => Self::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawLink {
    pub url: String,
    pub point: SourcePoint,
}

#[derive(Debug, Clone)]
pub struct ResolvedLink {
    pub target_rel_path: String,
    pub fragment: Option<String>,
    pub point: SourcePoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl Diagnostic {
    pub fn new(file: impl Into<String>, point: SourcePoint, message: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            line: point.line,
            column: point.column,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedMarkdown {
    pub frontmatter: Option<Frontmatter>,
    pub headings: IndexSet<String>,
    pub links: Vec<ResolvedLink>,
}

pub fn markdown_parse_options() -> ParseOptions {
    ParseOptions {
        constructs: Constructs {
            frontmatter: true,
            ..Constructs::gfm()
        },
        ..ParseOptions::default()
    }
}

pub fn parse_headings_only(source: &str) -> IndexSet<String> {
    let Ok(ast) = markdown::to_mdast(source, &markdown_parse_options()) else {
        return IndexSet::new();
    };
    let mut slugger = Slugger::default();
    let mut headings = IndexSet::new();
    collect_headings(&ast, &mut slugger, &mut headings);
    headings
}

pub fn parse_markdown_file(
    rel_path: &str,
    abs_path: &Path,
    repo_root: &Path,
    source: &str,
    governed: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> ParsedMarkdown {
    let options = markdown_parse_options();
    let ast = match markdown::to_mdast(source, &options) {
        Ok(node) => node,
        Err(err) => {
            let point = err
                .place
                .as_deref()
                .map(|place| match place {
                    markdown::message::Place::Point(p) => SourcePoint {
                        line: p.line,
                        column: p.column,
                    },
                    markdown::message::Place::Position(pos) => SourcePoint {
                        line: pos.start.line,
                        column: pos.start.column,
                    },
                })
                .unwrap_or_default();
            diagnostics.push(Diagnostic::new(
                rel_path,
                point,
                format!("Markdown parse error: {}", err.reason),
            ));
            return ParsedMarkdown {
                frontmatter: None,
                headings: IndexSet::new(),
                links: Vec::new(),
            };
        }
    };

    let frontmatter = extract_frontmatter(rel_path, &ast, governed, diagnostics);

    let mut slugger = Slugger::default();
    let mut headings = IndexSet::new();
    collect_headings(&ast, &mut slugger, &mut headings);

    let mut definitions = HashMap::new();
    collect_definitions(&ast, &mut definitions);

    let mut raw_links = Vec::new();
    collect_links(&ast, &definitions, rel_path, diagnostics, &mut raw_links);

    let parent_dir = abs_path.parent().unwrap_or(repo_root);
    let mut links = Vec::new();
    for raw in raw_links {
        if let Some(resolved) = resolve_link(rel_path, parent_dir, repo_root, &raw, diagnostics) {
            links.push(resolved);
        }
    }

    ParsedMarkdown {
        frontmatter,
        headings,
        links,
    }
}

fn extract_frontmatter(
    rel_path: &str,
    ast: &Node,
    governed: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Frontmatter> {
    if !governed {
        return None;
    }

    let Node::Root(root) = ast else {
        return None;
    };

    match root.children.first() {
        Some(Node::Yaml(yaml)) => {
            let base_line = yaml
                .position
                .as_ref()
                .map(|pos| pos.start.line)
                .unwrap_or(1);

            match serde_saphyr::from_str::<Frontmatter>(&yaml.value) {
                Ok(fm) => Some(fm),
                Err(err) => {
                    let point = err
                        .location()
                        .map(|loc| SourcePoint {
                            line: base_line + (loc.line() as usize),
                            column: loc.column() as usize,
                        })
                        .unwrap_or(SourcePoint {
                            line: base_line,
                            column: 1,
                        });
                    diagnostics.push(Diagnostic::new(
                        rel_path,
                        point,
                        format!("invalid YAML frontmatter: {err}"),
                    ));
                    None
                }
            }
        }
        Some(Node::Toml(toml)) => {
            diagnostics.push(Diagnostic::new(
                rel_path,
                SourcePoint::from(toml.position.as_ref()),
                "TOML frontmatter is not supported; use YAML frontmatter (---)",
            ));
            None
        }
        _ => {
            diagnostics.push(Diagnostic::new(
                rel_path,
                SourcePoint::default(),
                "missing YAML frontmatter block (expected description and tags)",
            ));
            None
        }
    }
}

fn collect_headings(node: &Node, slugger: &mut Slugger, headings: &mut IndexSet<String>) {
    if let Node::Heading(heading) = node {
        let text: String = heading.children.iter().map(ToString::to_string).collect();
        headings.insert(slugger.slug(&text));
    }
    if let Some(children) = node.children() {
        for child in children {
            collect_headings(child, slugger, headings);
        }
    }
}

fn collect_definitions(node: &Node, definitions: &mut HashMap<String, String>) {
    if let Node::Definition(Definition {
        identifier, url, ..
    }) = node
    {
        definitions
            .entry(identifier.clone())
            .or_insert_with(|| url.clone());
    }
    if let Some(children) = node.children() {
        for child in children {
            collect_definitions(child, definitions);
        }
    }
}

fn collect_links(
    node: &Node,
    definitions: &HashMap<String, String>,
    rel_path: &str,
    diagnostics: &mut Vec<Diagnostic>,
    out: &mut Vec<RawLink>,
) {
    match node {
        Node::Link(link) => {
            out.push(RawLink {
                url: link.url.clone(),
                point: SourcePoint::from(link.position.as_ref()),
            });
        }
        Node::Image(image) => {
            out.push(RawLink {
                url: image.url.clone(),
                point: SourcePoint::from(image.position.as_ref()),
            });
        }
        Node::LinkReference(link_ref) => {
            let point = SourcePoint::from(link_ref.position.as_ref());
            if let Some(url) = definitions.get(&link_ref.identifier) {
                out.push(RawLink {
                    url: url.clone(),
                    point,
                });
            } else {
                diagnostics.push(Diagnostic::new(
                    rel_path,
                    point,
                    format!("unresolved link reference '{}'", link_ref.identifier),
                ));
            }
        }
        Node::ImageReference(img_ref) => {
            let point = SourcePoint::from(img_ref.position.as_ref());
            if let Some(url) = definitions.get(&img_ref.identifier) {
                out.push(RawLink {
                    url: url.clone(),
                    point,
                });
            } else {
                diagnostics.push(Diagnostic::new(
                    rel_path,
                    point,
                    format!("unresolved image reference '{}'", img_ref.identifier),
                ));
            }
        }
        _ => {}
    }

    if let Some(children) = node.children() {
        for child in children {
            collect_links(child, definitions, rel_path, diagnostics, out);
        }
    }
}

fn resolve_link(
    current_rel_path: &str,
    parent_dir: &Path,
    repo_root: &Path,
    raw: &RawLink,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<ResolvedLink> {
    let trimmed = raw.url.trim();
    if trimmed.is_empty() {
        diagnostics.push(Diagnostic::new(
            current_rel_path,
            raw.point,
            "empty link destination",
        ));
        return None;
    }

    if trimmed.starts_with("//") || Url::parse(trimmed).is_ok() {
        return None;
    }

    let (without_fragment, raw_fragment) = match trimmed.split_once('#') {
        Some((path_part, frag)) => (path_part, Some(frag)),
        None => (trimmed, None),
    };
    let path_part = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);

    let decoded_fragment = match raw_fragment {
        Some(frag) => match percent_decode_str(frag).decode_utf8() {
            Ok(cow) => Some(cow.into_owned()),
            Err(_) => Some(frag.to_string()),
        },
        None => None,
    };

    if path_part.is_empty() {
        return Some(ResolvedLink {
            target_rel_path: current_rel_path.to_string(),
            fragment: decoded_fragment,
            point: raw.point,
        });
    }

    let decoded_path = match percent_decode_str(path_part).decode_utf8() {
        Ok(cow) => cow.into_owned(),
        Err(_) => {
            diagnostics.push(Diagnostic::new(
                current_rel_path,
                raw.point,
                format!("invalid percent-encoded path '{}'", path_part),
            ));
            return None;
        }
    };

    let joined = if let Some(stripped) = decoded_path.strip_prefix('/') {
        repo_root.join(stripped)
    } else {
        parent_dir.join(&decoded_path)
    };
    let cleaned = joined.clean();

    let Some(target_rel_path) = to_repo_rel(&cleaned, repo_root) else {
        diagnostics.push(Diagnostic::new(
            current_rel_path,
            raw.point,
            format!("link escapes repository root: '{}'", raw.url),
        ));
        return None;
    };

    Some(ResolvedLink {
        target_rel_path,
        fragment: decoded_fragment,
        point: raw.point,
    })
}
