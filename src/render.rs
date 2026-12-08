use std::fmt::Write;
use std::path::Path;

use anstyle::{AnsiColor, Color, Effects, Style};
use anyhow::{Result, bail};
use unicode_width::UnicodeWidthStr;

use crate::config::{tag_matches, to_cwd_rel};
use crate::document::Diagnostic;
use crate::graph::WorkspaceCatalog;

const KEY_STYLE: Style = Style::new()
    .fg_color(Some(Color::Ansi(AnsiColor::Cyan)))
    .effects(Effects::BOLD);
const DIM_STYLE: Style = Style::new().effects(Effects::DIMMED);
const ERR_STYLE: Style = Style::new()
    .fg_color(Some(Color::Ansi(AnsiColor::Red)))
    .effects(Effects::BOLD);
const OK_STYLE: Style = Style::new()
    .fg_color(Some(Color::Ansi(AnsiColor::Green)))
    .effects(Effects::BOLD);

#[derive(Debug, Clone, Copy)]
pub struct RenderMode {
    pub styled: bool,
    pub term_width: Option<usize>,
}

impl RenderMode {
    pub fn detect(is_tty: bool) -> Self {
        if is_tty {
            Self {
                styled: true,
                term_width: Some(textwrap::termwidth().max(60)),
            }
        } else {
            Self {
                styled: false,
                term_width: None,
            }
        }
    }
}

pub fn render_tags(ws: &WorkspaceCatalog, show_count: bool, mode: RenderMode) -> String {
    let rows: Vec<(String, Option<usize>, String)> = ws
        .loaded
        .config
        .tags
        .iter()
        .map(|(tag, desc)| {
            let count = show_count.then(|| {
                ws.governed_nodes()
                    .filter(|n| {
                        n.frontmatter
                            .as_ref()
                            .is_some_and(|fm| fm.tags.iter().any(|t| tag_matches(t, tag)))
                    })
                    .count()
            });
            (tag.clone(), count, normalize_ws(desc))
        })
        .collect();

    let tag_width = rows.iter().map(|(t, _, _)| t.len()).max().unwrap_or(0);
    let count_width = rows
        .iter()
        .filter_map(|(_, c, _)| c.map(|n| n.to_string().len()))
        .max()
        .unwrap_or(0);

    let mut out = String::new();
    for (tag, count, desc) in rows {
        let tag_pad = " ".repeat(tag_width.saturating_sub(tag.len()));
        let styled_tag = match tag.split_once('/') {
            Some((parent, child)) if mode.styled => format!(
                "{}{}",
                paint(&format!("{parent}/"), DIM_STYLE, true),
                paint(child, KEY_STYLE, true)
            ),
            _ => paint(&tag, KEY_STYLE, mode.styled),
        };

        let (prefix, plain_prefix_len) = match count {
            Some(n) => {
                let num_str = format!("{n:>count_width$}");
                let styled_num = paint(&num_str, DIM_STYLE, mode.styled);
                (
                    format!("{styled_tag}{tag_pad}  {styled_num}  "),
                    tag_width + 2 + count_width + 2,
                )
            }
            None => (format!("{styled_tag}{tag_pad}  "), tag_width + 2),
        };

        write_wrapped_row(&mut out, &prefix, plain_prefix_len, &desc, mode.term_width);
    }
    out
}

pub fn render_list(
    ws: &WorkspaceCatalog,
    raw_tags: &[String],
    cwd: &Path,
    mode: RenderMode,
) -> Result<String> {
    let wanted: Vec<&str> = raw_tags
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    let allowed: Vec<&str> = ws.loaded.config.tags.keys().map(String::as_str).collect();
    for &tag in &wanted {
        if !ws.loaded.config.tags.contains_key(tag) {
            bail!(
                "unknown tag '{}'; available tags: {}",
                tag,
                allowed.join(", ")
            );
        }
    }

    let mut rows: Vec<(String, String)> = Vec::new();
    for node in ws.governed_nodes() {
        let Some(fm) = &node.frontmatter else {
            continue;
        };
        if !wanted.is_empty()
            && !wanted
                .iter()
                .any(|&w| fm.tags.iter().any(|t| tag_matches(t, w)))
        {
            continue;
        }
        let abs_doc = ws.loaded.root_dir.join(&node.rel_path);
        let display_path = to_cwd_rel(&abs_doc, cwd);
        rows.push((display_path, normalize_ws(&fm.description)));
    }

    if rows.is_empty() {
        return Ok(String::new());
    }

    let max_path_width = rows
        .iter()
        .map(|(p, _)| UnicodeWidthStr::width(p.as_str()))
        .max()
        .unwrap_or(0);
    let mut out = String::new();

    match mode.term_width {
        Some(tw) if max_path_width + 2 + 55 > tw => {
            for (path, desc) in rows {
                let styled_path = paint(&path, KEY_STYLE, mode.styled);
                let _ = writeln!(out, "{styled_path}");
                write_wrapped_row(&mut out, "  ", 2, &desc, Some(tw));
            }
        }
        maybe_tw => {
            for (path, desc) in rows {
                let styled_path = paint(&path, KEY_STYLE, mode.styled);
                let path_w = UnicodeWidthStr::width(path.as_str());
                let pad = " ".repeat(max_path_width.saturating_sub(path_w));
                let prefix = format!("{styled_path}{pad}  ");
                write_wrapped_row(&mut out, &prefix, max_path_width + 2, &desc, maybe_tw);
            }
        }
    }

    Ok(out)
}

pub fn render_check(ws: &WorkspaceCatalog, cwd: &Path, mode: RenderMode) -> String {
    let mut out = String::new();
    if ws.diagnostics.is_empty() {
        let doc_count = ws.governed_nodes().count();
        let ok = paint("ok", OK_STYLE, mode.styled);
        let _ = writeln!(
            out,
            "{ok}: {doc_count} documents, {} links checked",
            ws.checked_link_count
        );
        return out;
    }

    for Diagnostic {
        file,
        line,
        column,
        message,
    } in &ws.diagnostics
    {
        let abs = ws.loaded.root_dir.join(file);
        let display_path = to_cwd_rel(&abs, cwd);
        let loc = paint(
            &format!("{display_path}:{line}:{column}"),
            KEY_STYLE,
            mode.styled,
        );
        let err_label = paint("error", ERR_STYLE, mode.styled);
        let _ = writeln!(out, "{loc}: {err_label}: {message}");
    }

    let err_label = paint("error", ERR_STYLE, mode.styled);
    let _ = writeln!(
        out,
        "{err_label}: check failed with {} issue(s)",
        ws.diagnostics.len()
    );
    out
}

fn write_wrapped_row(
    out: &mut String,
    first_prefix: &str,
    prefix_width: usize,
    desc: &str,
    term_width: Option<usize>,
) {
    let Some(tw) = term_width else {
        let _ = writeln!(out, "{first_prefix}{desc}");
        return;
    };

    let avail = tw.saturating_sub(prefix_width).max(28);
    let lines = textwrap::wrap(desc, avail);
    if lines.is_empty() {
        let _ = writeln!(out, "{}", first_prefix.trim_end());
        return;
    }

    let continuation_indent = " ".repeat(prefix_width);
    for (i, line) in lines.iter().enumerate() {
        if i == 0 {
            let _ = writeln!(out, "{first_prefix}{line}");
        } else {
            let _ = writeln!(out, "{continuation_indent}{line}");
        }
    }
}

fn normalize_ws(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn paint(text: &str, style: Style, enabled: bool) -> String {
    if enabled {
        format!("{style}{text}{style:#}")
    } else {
        text.to_string()
    }
}
