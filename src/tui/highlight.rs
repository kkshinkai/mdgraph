use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use github_slugger::Slugger;
use markdown::mdast::{Definition, Node};
use path_clean::PathClean;
use percent_encoding::percent_decode_str;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Style as SyntectStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;
use textwrap::WordSeparator;
use textwrap::core::{Word, break_words};
use textwrap::wrap_algorithms::{Penalties, wrap_optimal_fit};
use two_face::theme::EmbeddedThemeName;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use url::Url;

use crate::config::to_repo_rel;

const DEL_LINE_BG: Color = Color::Rgb(58, 22, 26);
const DEL_WORD_BG: Color = Color::Rgb(118, 34, 42);
const DEL_GUTTER_FG: Color = Color::Rgb(248, 81, 73);
const DEL_TEXT_FG: Color = Color::Rgb(255, 218, 218);

const INS_LINE_BG: Color = Color::Rgb(20, 52, 28);
const INS_WORD_BG: Color = Color::Rgb(38, 102, 54);
const INS_GUTTER_FG: Color = Color::Rgb(63, 185, 80);
const INS_TEXT_FG: Color = Color::Rgb(220, 255, 226);

const DIFF_PLAIN_FG: Color = Color::Rgb(230, 237, 243);
const GUTTER_DIM_FG: Color = Color::DarkGray;
const OVERFLOW_MARK_FG: Color = Color::Cyan;
const LINK_FG: Color = Color::Rgb(88, 166, 255);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTarget {
    pub rel_path: String,
    pub fragment: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StyledSeg {
    pub text: String,
    pub style: Style,
    pub link: Option<LinkTarget>,
}

#[derive(Debug, Clone)]
pub struct LogicalLine {
    pub tag: ChangeTag,
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
    pub nowrap: bool,
    pub segments: Vec<StyledSeg>,
}

#[derive(Debug, Clone)]
pub struct PreparedDocument {
    pub has_diff: bool,
    pub logical_lines: Vec<LogicalLine>,
    pub heading_lines: HashMap<String, usize>,
}

#[derive(Debug, Clone)]
pub struct WrappedDocument {
    pub lines: Vec<Line<'static>>,
    pub row_links: Vec<Vec<(Range<u16>, LinkTarget)>>,
    pub heading_visual_rows: HashMap<String, usize>,
    pub diff_row_offsets: Vec<usize>,
    pub max_h_scroll: usize,
}

pub struct DocLinkContext<'a> {
    pub doc_rel_path: &'a str,
    pub repo_root: &'a Path,
    pub governed_paths: &'a HashSet<String>,
}

pub struct Highlighter {
    syntax_set: SyntaxSet,
    ansi_theme: Theme,
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl Highlighter {
    pub fn new() -> Self {
        let syntax_set = two_face::syntax::extra_newlines();
        let extra_themes = two_face::theme::extra();
        let ansi_theme = extra_themes.get(EmbeddedThemeName::Ansi).clone();
        let _ = ThemeSet::new();
        Self {
            syntax_set,
            ansi_theme,
        }
    }

    pub fn prepare(
        &self,
        ext: &str,
        old_source: &str,
        new_source: &str,
        link_ctx: Option<&DocLinkContext<'_>>,
    ) -> PreparedDocument {
        let syntax = self
            .syntax_set
            .find_syntax_by_extension(ext)
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text());

        let is_md = ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown");
        let md_info = if is_md {
            analyze_markdown_source(new_source, link_ctx)
        } else {
            MarkdownSourceInfo::default()
        };

        let new_line_byte_starts = compute_line_byte_starts(new_source);

        if old_source == new_source {
            let new_tokens = self.tokenize_lines(syntax, new_source);
            let logical_lines = LinesWithEndings::from(new_source)
                .enumerate()
                .map(|(idx, raw_line)| {
                    let line_no = idx + 1;
                    let clean = strip_newline(raw_line);
                    let spans = new_tokens.get(idx).map(Vec::as_slice).unwrap_or(&[]);
                    let line_links = links_for_new_line(
                        idx,
                        clean.len(),
                        &new_line_byte_starts,
                        &md_info.byte_links,
                    );
                    let segments =
                        expand_tabs_in_segments(build_equal_segments(clean, spans, &line_links));
                    LogicalLine {
                        tag: ChangeTag::Equal,
                        old_no: Some(line_no),
                        new_no: Some(line_no),
                        nowrap: md_info.nowrap_lines.contains(&line_no),
                        segments,
                    }
                })
                .collect();
            return PreparedDocument {
                has_diff: false,
                logical_lines,
                heading_lines: md_info.heading_lines,
            };
        }

        let old_nowrap = if is_md {
            analyze_markdown_source(old_source, None).nowrap_lines
        } else {
            HashSet::new()
        };
        let old_tokens = self.tokenize_lines(syntax, old_source);
        let new_tokens = self.tokenize_lines(syntax, new_source);

        let diff = TextDiff::from_lines(old_source, new_source);
        let mut logical_lines = Vec::new();

        for op in diff.ops() {
            for change in diff.iter_inline_changes(op) {
                let tag = change.tag();
                let old_no = change.old_index().map(|i| i + 1);
                let new_no = change.new_index().map(|i| i + 1);

                let nowrap = match tag {
                    ChangeTag::Delete => old_no.is_some_and(|n| old_nowrap.contains(&n)),
                    ChangeTag::Insert | ChangeTag::Equal => {
                        new_no.is_some_and(|n| md_info.nowrap_lines.contains(&n))
                    }
                };

                let syntax_spans = match tag {
                    ChangeTag::Delete => change
                        .old_index()
                        .and_then(|i| old_tokens.get(i))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                    ChangeTag::Insert | ChangeTag::Equal => change
                        .new_index()
                        .and_then(|i| new_tokens.get(i))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                };

                let mut full_line = String::new();
                let mut emph_ranges: Vec<(Range<usize>, bool)> = Vec::new();
                for (emphasized, piece) in change.iter_strings_lossy() {
                    let clean_piece = strip_newline(&piece);
                    if clean_piece.is_empty() {
                        continue;
                    }
                    let start = full_line.len();
                    full_line.push_str(clean_piece);
                    let end = full_line.len();
                    emph_ranges.push((start..end, emphasized));
                }

                let line_links = match tag {
                    ChangeTag::Delete => Vec::new(),
                    ChangeTag::Equal | ChangeTag::Insert => change
                        .new_index()
                        .map(|idx| {
                            links_for_new_line(
                                idx,
                                full_line.len(),
                                &new_line_byte_starts,
                                &md_info.byte_links,
                            )
                        })
                        .unwrap_or_default(),
                };

                let raw_segments = match tag {
                    ChangeTag::Equal => build_equal_segments(&full_line, syntax_spans, &line_links),
                    ChangeTag::Delete | ChangeTag::Insert => build_diff_segments(
                        &full_line,
                        syntax_spans,
                        &emph_ranges,
                        &line_links,
                        tag,
                    ),
                };

                logical_lines.push(LogicalLine {
                    tag,
                    old_no,
                    new_no,
                    nowrap,
                    segments: expand_tabs_in_segments(raw_segments),
                });
            }
        }

        PreparedDocument {
            has_diff: true,
            logical_lines,
            heading_lines: md_info.heading_lines,
        }
    }

    fn tokenize_lines(
        &self,
        syntax: &SyntaxReference,
        source: &str,
    ) -> Vec<Vec<(Range<usize>, Style)>> {
        let mut hl = HighlightLines::new(syntax, &self.ansi_theme);
        let mut out = Vec::new();

        for line in LinesWithEndings::from(source) {
            let clean_len = strip_newline(line).len();
            let mut line_spans = Vec::new();
            let mut offset = 0usize;

            if let Ok(ranges) = hl.highlight_line(line, &self.syntax_set) {
                for (syn_style, slice) in ranges {
                    let start = offset.min(clean_len);
                    offset += slice.len();
                    let end = offset.min(clean_len);
                    if start < end {
                        line_spans.push((start..end, convert_syntect_style(syn_style)));
                    }
                }
            }
            if offset < clean_len {
                line_spans.push((offset..clean_len, Style::default()));
            }
            out.push(line_spans);
        }
        out
    }
}

impl PreparedDocument {
    pub fn wrap_to_width(&self, inner_width: usize, requested_h_scroll: usize) -> WrappedDocument {
        let gutter_width = if self.has_diff { 12 } else { 7 };
        let content_width = inner_width.saturating_sub(gutter_width).max(12);

        let max_nowrap_width = self
            .logical_lines
            .iter()
            .filter(|l| l.nowrap)
            .map(|l| {
                l.segments
                    .iter()
                    .map(|s| UnicodeWidthStr::width(s.text.as_str()))
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0);
        let max_h_scroll = max_nowrap_width.saturating_sub(content_width);
        let h_scroll = requested_h_scroll.min(max_h_scroll);

        let mut lines = Vec::with_capacity(self.logical_lines.len());
        let mut row_links = Vec::with_capacity(self.logical_lines.len());
        let mut new_line_to_visual_row: HashMap<usize, usize> = HashMap::new();
        let mut diff_row_offsets = Vec::new();
        let mut prev_was_diff = false;

        if self.logical_lines.is_empty() {
            lines.push(Line::from(Span::styled(
                "  (empty file)",
                Style::default().fg(GUTTER_DIM_FG),
            )));
            row_links.push(Vec::new());
            return WrappedDocument {
                lines,
                row_links,
                heading_visual_rows: HashMap::new(),
                diff_row_offsets,
                max_h_scroll: 0,
            };
        }

        for logical in &self.logical_lines {
            if let Some(n) = logical.new_no {
                new_line_to_visual_row.entry(n).or_insert(lines.len());
            }

            let is_diff = logical.tag != ChangeTag::Equal;
            if is_diff && !prev_was_diff {
                diff_row_offsets.push(lines.len());
            }
            prev_was_diff = is_diff;

            let line_bg = match logical.tag {
                ChangeTag::Equal => None,
                ChangeTag::Delete => Some(DEL_LINE_BG),
                ChangeTag::Insert => Some(INS_LINE_BG),
            };

            if logical.nowrap {
                let sliced = slice_nowrap_segments(
                    &logical.segments,
                    h_scroll,
                    content_width,
                    gutter_width as u16,
                    line_bg,
                );
                let mut spans = Vec::with_capacity(sliced.spans.len() + 4);
                push_gutter(
                    &mut spans,
                    self.has_diff,
                    logical,
                    true,
                    sliced.clipped_left,
                );
                spans.extend(sliced.spans);

                if sliced.clipped_right {
                    let mut mark_style = Style::default()
                        .fg(OVERFLOW_MARK_FG)
                        .add_modifier(Modifier::BOLD);
                    if let Some(bg) = line_bg {
                        mark_style = mark_style.bg(bg);
                    }
                    spans.push(Span::styled("▸", mark_style));
                } else if let Some(bg) = line_bg
                    && sliced.emitted_cols < content_width
                {
                    spans.push(Span::styled(
                        " ".repeat(content_width - sliced.emitted_cols),
                        Style::default().bg(bg),
                    ));
                }
                lines.push(Line::from(spans));
                row_links.push(sliced.links);
                continue;
            }

            let wrapped_rows = wrap_prose_segments(
                &logical.segments,
                content_width,
                gutter_width as u16,
                line_bg,
            );
            for (row_idx, (row_spans, links_on_row, row_cols)) in
                wrapped_rows.into_iter().enumerate()
            {
                let mut spans = Vec::with_capacity(row_spans.len() + 3);
                push_gutter(&mut spans, self.has_diff, logical, row_idx == 0, false);
                spans.extend(row_spans);

                if let Some(bg) = line_bg
                    && row_cols < content_width
                {
                    spans.push(Span::styled(
                        " ".repeat(content_width - row_cols),
                        Style::default().bg(bg),
                    ));
                }
                lines.push(Line::from(spans));
                row_links.push(links_on_row);
            }
        }

        let mut heading_visual_rows = HashMap::new();
        for (slug, &line_no) in &self.heading_lines {
            if let Some(&vrow) = new_line_to_visual_row.get(&line_no) {
                heading_visual_rows.insert(slug.clone(), vrow);
            }
        }

        WrappedDocument {
            lines,
            row_links,
            heading_visual_rows,
            diff_row_offsets,
            max_h_scroll,
        }
    }
}

#[derive(Default)]
struct MarkdownSourceInfo {
    nowrap_lines: HashSet<usize>,
    heading_lines: HashMap<String, usize>,
    byte_links: Vec<(Range<usize>, LinkTarget)>,
}

fn analyze_markdown_source(
    source: &str,
    link_ctx: Option<&DocLinkContext<'_>>,
) -> MarkdownSourceInfo {
    let mut info = MarkdownSourceInfo::default();
    let Ok(ast) = markdown::to_mdast(source, &crate::document::markdown_parse_options()) else {
        return info;
    };

    let mut definitions = HashMap::new();
    collect_md_definitions(&ast, &mut definitions);

    let mut slugger = Slugger::default();
    walk_markdown_ast(&ast, &definitions, &mut slugger, link_ctx, &mut info);
    info
}

fn collect_md_definitions(node: &Node, out: &mut HashMap<String, String>) {
    if let Node::Definition(Definition {
        identifier, url, ..
    }) = node
    {
        out.entry(identifier.clone()).or_insert_with(|| url.clone());
    }
    if let Some(children) = node.children() {
        for child in children {
            collect_md_definitions(child, out);
        }
    }
}

fn walk_markdown_ast(
    node: &Node,
    definitions: &HashMap<String, String>,
    slugger: &mut Slugger,
    link_ctx: Option<&DocLinkContext<'_>>,
    info: &mut MarkdownSourceInfo,
) {
    match node {
        Node::Code(_) | Node::Table(_) => {
            if let Some(pos) = node.position() {
                for line in pos.start.line..=pos.end.line {
                    info.nowrap_lines.insert(line);
                }
            }
        }
        Node::Heading(heading) => {
            let text: String = heading.children.iter().map(ToString::to_string).collect();
            let slug = slugger.slug(&text);
            if let Some(pos) = &heading.position {
                info.heading_lines.insert(slug, pos.start.line);
            }
        }
        Node::Link(link) => {
            if let Some(ctx) = link_ctx
                && let Some(pos) = &link.position
                && let Some(target) = resolve_governed_link(&link.url, ctx)
            {
                info.byte_links
                    .push((pos.start.offset..pos.end.offset, target));
            }
        }
        Node::LinkReference(link_ref) => {
            if let Some(ctx) = link_ctx
                && let Some(pos) = &link_ref.position
                && let Some(url) = definitions.get(&link_ref.identifier)
                && let Some(target) = resolve_governed_link(url, ctx)
            {
                info.byte_links
                    .push((pos.start.offset..pos.end.offset, target));
            }
        }
        _ => {}
    }

    if let Some(children) = node.children() {
        for child in children {
            walk_markdown_ast(child, definitions, slugger, link_ctx, info);
        }
    }
}

fn resolve_governed_link(raw_url: &str, ctx: &DocLinkContext<'_>) -> Option<LinkTarget> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || Url::parse(trimmed).is_ok() {
        return None;
    }

    let (without_frag, raw_frag) = match trimmed.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (trimmed, None),
    };
    let path_part = without_frag.split('?').next().unwrap_or(without_frag);
    let fragment = raw_frag.map(|f| {
        percent_decode_str(f)
            .decode_utf8()
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| f.to_string())
    });

    if path_part.is_empty() {
        if ctx.governed_paths.contains(ctx.doc_rel_path) {
            return Some(LinkTarget {
                rel_path: ctx.doc_rel_path.to_string(),
                fragment,
            });
        }
        return None;
    }

    let decoded = percent_decode_str(path_part)
        .decode_utf8()
        .ok()?
        .into_owned();
    let abs_current = ctx.repo_root.join(ctx.doc_rel_path);
    let parent_dir = abs_current.parent().unwrap_or(ctx.repo_root);
    let joined = if let Some(stripped) = decoded.strip_prefix('/') {
        ctx.repo_root.join(stripped)
    } else {
        parent_dir.join(&decoded)
    };
    let cleaned = joined.clean();
    let target_rel = to_repo_rel(&cleaned, ctx.repo_root)?;

    if ctx.governed_paths.contains(&target_rel) {
        Some(LinkTarget {
            rel_path: target_rel,
            fragment,
        })
    } else {
        None
    }
}

fn compute_line_byte_starts(source: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut offset = 0usize;
    for raw in LinesWithEndings::from(source) {
        starts.push(offset);
        offset += raw.len();
    }
    starts
}

fn links_for_new_line(
    line_idx: usize,
    clean_len: usize,
    line_starts: &[usize],
    byte_links: &[(Range<usize>, LinkTarget)],
) -> Vec<(Range<usize>, LinkTarget)> {
    let Some(&line_start) = line_starts.get(line_idx) else {
        return Vec::new();
    };
    let line_end = line_start + clean_len;
    let mut out = Vec::new();
    for (range, target) in byte_links {
        let s = range.start.max(line_start);
        let e = range.end.min(line_end);
        if s < e {
            out.push(((s - line_start)..(e - line_start), target.clone()));
        }
    }
    out
}

fn expand_tabs_in_segments(segments: Vec<StyledSeg>) -> Vec<StyledSeg> {
    let mut col = 0usize;
    let mut out = Vec::with_capacity(segments.len());

    for seg in segments {
        if !seg.text.contains('\t') {
            col += UnicodeWidthStr::width(seg.text.as_str());
            out.push(seg);
            continue;
        }
        let mut expanded = String::with_capacity(seg.text.len() + 4);
        for ch in seg.text.chars() {
            if ch == '\t' {
                let spaces = 4 - (col % 4);
                for _ in 0..spaces {
                    expanded.push(' ');
                }
                col += spaces;
            } else {
                expanded.push(ch);
                col += UnicodeWidthChar::width(ch).unwrap_or(0);
            }
        }
        out.push(StyledSeg {
            text: expanded,
            style: seg.style,
            link: seg.link,
        });
    }
    out
}

fn push_gutter(
    spans: &mut Vec<Span<'static>>,
    has_diff: bool,
    logical: &LogicalLine,
    first_subrow: bool,
    clipped_left: bool,
) {
    let trail = if clipped_left { '◂' } else { ' ' };

    if !has_diff {
        let prefix = if first_subrow {
            match logical.new_no {
                Some(n) => format!("{n:>4} │"),
                None => "     │".to_string(),
            }
        } else {
            "   ↪ │".to_string()
        };
        spans.push(Span::styled(prefix, Style::default().fg(GUTTER_DIM_FG)));
        let trail_style = if clipped_left {
            Style::default()
                .fg(OVERFLOW_MARK_FG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(GUTTER_DIM_FG)
        };
        spans.push(Span::styled(trail.to_string(), trail_style));
        return;
    }

    let (fg, bg, sign) = match logical.tag {
        ChangeTag::Equal => (GUTTER_DIM_FG, None, ' '),
        ChangeTag::Delete => (DEL_GUTTER_FG, Some(DEL_LINE_BG), '-'),
        ChangeTag::Insert => (INS_GUTTER_FG, Some(INS_LINE_BG), '+'),
    };
    let mut style = Style::default().fg(fg);
    if let Some(bg_col) = bg {
        style = style.bg(bg_col);
    }

    let text = if first_subrow {
        let old_s = logical
            .old_no
            .map(|n| format!("{n:>4}"))
            .unwrap_or_else(|| "    ".to_string());
        let new_s = logical
            .new_no
            .map(|n| format!("{n:>4}"))
            .unwrap_or_else(|| "    ".to_string());
        format!("{old_s} {new_s} {sign}")
    } else {
        let cont_mark = if logical.tag == ChangeTag::Equal {
            '↪'
        } else {
            sign
        };
        format!("          {cont_mark}")
    };

    spans.push(Span::styled(text, style));
    let mut trail_style = if clipped_left {
        Style::default()
            .fg(OVERFLOW_MARK_FG)
            .add_modifier(Modifier::BOLD)
    } else {
        style
    };
    if let Some(bg_col) = bg {
        trail_style = trail_style.bg(bg_col);
    }
    spans.push(Span::styled(trail.to_string(), trail_style));
}

type WrappedProseRow = (Vec<Span<'static>>, Vec<(Range<u16>, LinkTarget)>, usize);

fn wrap_prose_segments(
    segments: &[StyledSeg],
    max_width: usize,
    gutter_width: u16,
    line_bg: Option<Color>,
) -> Vec<WrappedProseRow> {
    if segments.is_empty() {
        return vec![(Vec::new(), Vec::new(), 0)];
    }

    let total_bytes: usize = segments.iter().map(|s| s.text.len()).sum();
    let mut full_text = String::with_capacity(total_bytes);
    let mut byte_styles: Vec<(Range<usize>, Style, Option<LinkTarget>)> =
        Vec::with_capacity(segments.len());

    for seg in segments {
        if seg.text.is_empty() {
            continue;
        }
        let start = full_text.len();
        full_text.push_str(&seg.text);
        let end = full_text.len();
        byte_styles.push((start..end, seg.style, seg.link.clone()));
    }

    let total_width = UnicodeWidthStr::width(full_text.as_str());
    if total_width <= max_width {
        let (spans, links) = build_row_from_byte_range(
            &full_text,
            &byte_styles,
            0..full_text.len(),
            0,
            gutter_width,
            line_bg,
        );
        return vec![(spans, links, total_width)];
    }

    let hanging = detect_hanging_indent(&full_text, max_width);
    let subsequent_width = max_width.saturating_sub(hanging).max(8);

    let raw_words: Vec<Word<'_>> = WordSeparator::UnicodeBreakProperties
        .find_words(&full_text)
        .collect();

    if raw_words.is_empty() {
        return slice_fallback_by_columns(
            &full_text,
            &byte_styles,
            max_width,
            gutter_width,
            line_bg,
        );
    }

    let broken_words = break_words(raw_words, subsequent_width);
    let widths = [max_width as f64, subsequent_width as f64];
    let wrapped_lines = match wrap_optimal_fit(&broken_words, &widths, &Penalties::new()) {
        Ok(lines) => lines,
        Err(_) => {
            return slice_fallback_by_columns(
                &full_text,
                &byte_styles,
                max_width,
                gutter_width,
                line_bg,
            );
        }
    };

    let base_ptr = full_text.as_ptr() as usize;
    let end_ptr = base_ptr + full_text.len();
    let mut rows = Vec::with_capacity(wrapped_lines.len());

    for (line_idx, line_words) in wrapped_lines.iter().enumerate() {
        let Some(first) = line_words.first() else {
            continue;
        };
        let Some(last) = line_words.last() else {
            continue;
        };

        let first_ptr = first.word.as_ptr() as usize;
        let last_end_ptr = (last.word.as_ptr() as usize) + last.word.len();

        if first_ptr < base_ptr || last_end_ptr > end_ptr {
            return slice_fallback_by_columns(
                &full_text,
                &byte_styles,
                max_width,
                gutter_width,
                line_bg,
            );
        }

        let slice_start = if line_idx == 0 {
            0
        } else {
            first_ptr - base_ptr
        };
        let slice_end = (last_end_ptr - base_ptr).max(slice_start);
        let indent = if line_idx > 0 { hanging } else { 0 };

        let (row_spans, links) = build_row_from_byte_range(
            &full_text,
            &byte_styles,
            slice_start..slice_end,
            indent,
            gutter_width,
            line_bg,
        );
        let row_width: usize = row_spans
            .iter()
            .map(|sp| UnicodeWidthStr::width(sp.content.as_ref()))
            .sum();
        rows.push((row_spans, links, row_width));
    }

    if rows.is_empty() {
        vec![(Vec::new(), Vec::new(), 0)]
    } else {
        rows
    }
}

fn build_row_from_byte_range(
    full_text: &str,
    byte_styles: &[(Range<usize>, Style, Option<LinkTarget>)],
    target: Range<usize>,
    hanging_indent: usize,
    gutter_width: u16,
    line_bg: Option<Color>,
) -> (Vec<Span<'static>>, Vec<(Range<u16>, LinkTarget)>) {
    let mut spans = Vec::new();
    let mut links: Vec<(Range<u16>, LinkTarget)> = Vec::new();
    let mut cur_x = gutter_width;

    if hanging_indent > 0 {
        let indent_style = match line_bg {
            Some(bg) => Style::default().bg(bg),
            None => Style::default(),
        };
        spans.push(Span::styled(" ".repeat(hanging_indent), indent_style));
        cur_x = cur_x.saturating_add(hanging_indent as u16);
    }

    for (range, style, link) in byte_styles {
        let start = range.start.max(target.start);
        let end = range.end.min(target.end);
        if start < end
            && let Some(sub) = full_text.get(start..end)
            && !sub.is_empty()
        {
            let w = UnicodeWidthStr::width(sub) as u16;
            if let Some(lnk) = link
                && w > 0
            {
                push_or_merge_link(&mut links, cur_x..(cur_x + w), lnk);
            }
            cur_x = cur_x.saturating_add(w);
            spans.push(Span::styled(sub.to_string(), *style));
        }
    }

    (spans, links)
}

fn push_or_merge_link(
    links: &mut Vec<(Range<u16>, LinkTarget)>,
    cols: Range<u16>,
    target: &LinkTarget,
) {
    if let Some((prev_range, prev_target)) = links.last_mut()
        && prev_range.end == cols.start
        && prev_target == target
    {
        prev_range.end = cols.end;
        return;
    }
    links.push((cols, target.clone()));
}

fn detect_hanging_indent(line: &str, max_width: usize) -> usize {
    let cap = (max_width / 3).min(16);
    let bytes = line.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() && bytes[i] == b' ' {
        i += 1;
    }

    let mut quote_advanced = false;
    while i < bytes.len() && bytes[i] == b'>' {
        i += 1;
        quote_advanced = true;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
    }

    if i + 1 < bytes.len() && matches!(bytes[i], b'-' | b'*' | b'+') && bytes[i + 1] == b' ' {
        i += 2;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i + 3 < bytes.len()
            && bytes[i] == b'['
            && matches!(bytes[i + 1], b' ' | b'x' | b'X')
            && bytes[i + 2] == b']'
            && bytes[i + 3] == b' '
        {
            i += 4;
        }
    } else {
        let digit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() && (i - digit_start) < 4 {
            i += 1;
        }
        if i > digit_start
            && i + 1 < bytes.len()
            && matches!(bytes[i], b'.' | b')')
            && bytes[i + 1] == b' '
        {
            i += 2;
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
        } else if !quote_advanced {
            i = digit_start;
        }
    }

    i.min(cap)
}

fn slice_fallback_by_columns(
    full_text: &str,
    byte_styles: &[(Range<usize>, Style, Option<LinkTarget>)],
    max_width: usize,
    gutter_width: u16,
    line_bg: Option<Color>,
) -> Vec<WrappedProseRow> {
    let mut rows = Vec::new();
    let mut row_start = 0usize;
    let mut cur_width = 0usize;

    for (idx, ch) in full_text.char_indices() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cur_width + w > max_width && idx > row_start {
            let (spans, links) = build_row_from_byte_range(
                full_text,
                byte_styles,
                row_start..idx,
                0,
                gutter_width,
                line_bg,
            );
            rows.push((spans, links, cur_width));
            row_start = idx;
            cur_width = 0;
        }
        cur_width += w;
    }

    if row_start < full_text.len() {
        let (spans, links) = build_row_from_byte_range(
            full_text,
            byte_styles,
            row_start..full_text.len(),
            0,
            gutter_width,
            line_bg,
        );
        rows.push((spans, links, cur_width));
    }

    if rows.is_empty() {
        vec![(Vec::new(), Vec::new(), 0)]
    } else {
        rows
    }
}

struct SlicedNowrapRow {
    spans: Vec<Span<'static>>,
    links: Vec<(Range<u16>, LinkTarget)>,
    emitted_cols: usize,
    clipped_left: bool,
    clipped_right: bool,
}

fn slice_nowrap_segments(
    segments: &[StyledSeg],
    h_scroll: usize,
    content_width: usize,
    gutter_width: u16,
    line_bg: Option<Color>,
) -> SlicedNowrapRow {
    let total_width: usize = segments
        .iter()
        .map(|s| UnicodeWidthStr::width(s.text.as_str()))
        .sum();
    let clipped_left = h_scroll > 0 && total_width > 0;
    let clipped_right = total_width > h_scroll + content_width;

    let target_cols = if clipped_right {
        content_width.saturating_sub(1)
    } else {
        content_width
    };

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut links: Vec<(Range<u16>, LinkTarget)> = Vec::new();
    let mut col = 0usize;
    let mut emitted_cols = 0usize;

    let pad_style = match line_bg {
        Some(bg) => Style::default().bg(bg),
        None => Style::default(),
    };

    for seg in segments {
        let mut buf = String::new();
        let seg_start_emit = emitted_cols;

        for ch in seg.text.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            let char_start = col;
            let char_end = col + w;
            col = char_end;

            if char_end <= h_scroll {
                continue;
            }

            if char_start < h_scroll && char_end > h_scroll {
                let pad_w = (char_end - h_scroll).min(target_cols.saturating_sub(emitted_cols));
                if pad_w > 0 {
                    spans.push(Span::styled(" ".repeat(pad_w), seg.style));
                    emitted_cols += pad_w;
                }
                continue;
            }

            if emitted_cols >= target_cols {
                break;
            }

            if emitted_cols + w > target_cols {
                if !buf.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut buf), seg.style));
                }
                let rem = target_cols - emitted_cols;
                if rem > 0 {
                    spans.push(Span::styled(" ".repeat(rem), pad_style));
                    emitted_cols += rem;
                }
                break;
            }

            buf.push(ch);
            emitted_cols += w;
        }

        if !buf.is_empty() {
            spans.push(Span::styled(buf, seg.style));
        }

        if let Some(lnk) = &seg.link
            && emitted_cols > seg_start_emit
        {
            let x0 = gutter_width + (seg_start_emit as u16);
            let x1 = gutter_width + (emitted_cols as u16);
            push_or_merge_link(&mut links, x0..x1, lnk);
        }

        if emitted_cols >= target_cols {
            break;
        }
    }

    if clipped_right && emitted_cols < target_cols {
        let rem = target_cols - emitted_cols;
        spans.push(Span::styled(" ".repeat(rem), pad_style));
        emitted_cols += rem;
    }

    SlicedNowrapRow {
        spans,
        links,
        emitted_cols,
        clipped_left,
        clipped_right,
    }
}

fn build_equal_segments(
    line: &str,
    syntax_spans: &[(Range<usize>, Style)],
    line_links: &[(Range<usize>, LinkTarget)],
) -> Vec<StyledSeg> {
    if line.is_empty() {
        return Vec::new();
    }

    if line_links.is_empty() {
        if syntax_spans.is_empty() {
            return vec![StyledSeg {
                text: line.to_string(),
                style: Style::default(),
                link: None,
            }];
        }
        return syntax_spans
            .iter()
            .filter_map(|(range, style)| {
                let slice = line.get(range.clone())?;
                if slice.is_empty() {
                    None
                } else {
                    Some(StyledSeg {
                        text: slice.to_string(),
                        style: *style,
                        link: None,
                    })
                }
            })
            .collect();
    }

    let mut boundaries = Vec::with_capacity((syntax_spans.len() + line_links.len()) * 2 + 2);
    boundaries.push(0);
    boundaries.push(line.len());
    for (r, _) in syntax_spans {
        boundaries.push(r.start.min(line.len()));
        boundaries.push(r.end.min(line.len()));
    }
    for (r, _) in line_links {
        boundaries.push(r.start.min(line.len()));
        boundaries.push(r.end.min(line.len()));
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut out = Vec::new();
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        let Some(slice) = line.get(start..end) else {
            continue;
        };
        let mut style = syntax_spans
            .iter()
            .find(|(r, _)| r.start <= start && end <= r.end)
            .map(|(_, s)| *s)
            .unwrap_or_default();
        let link = line_links
            .iter()
            .find(|(r, _)| r.start <= start && end <= r.end)
            .map(|(_, t)| t.clone());
        if link.is_some() {
            style = style.fg(LINK_FG).add_modifier(Modifier::UNDERLINED);
        }
        out.push(StyledSeg {
            text: slice.to_string(),
            style,
            link,
        });
    }
    out
}

fn build_diff_segments(
    line: &str,
    syntax_spans: &[(Range<usize>, Style)],
    emph_ranges: &[(Range<usize>, bool)],
    line_links: &[(Range<usize>, LinkTarget)],
    tag: ChangeTag,
) -> Vec<StyledSeg> {
    let (line_bg, word_bg, word_fg) = match tag {
        ChangeTag::Delete => (DEL_LINE_BG, DEL_WORD_BG, DEL_TEXT_FG),
        ChangeTag::Insert => (INS_LINE_BG, INS_WORD_BG, INS_TEXT_FG),
        ChangeTag::Equal => return build_equal_segments(line, syntax_spans, line_links),
    };

    if line.is_empty() {
        return Vec::new();
    }

    let mut boundaries =
        Vec::with_capacity((syntax_spans.len() + emph_ranges.len() + line_links.len()) * 2 + 2);
    boundaries.push(0);
    boundaries.push(line.len());
    for (r, _) in syntax_spans {
        boundaries.push(r.start.min(line.len()));
        boundaries.push(r.end.min(line.len()));
    }
    for (r, _) in emph_ranges {
        boundaries.push(r.start.min(line.len()));
        boundaries.push(r.end.min(line.len()));
    }
    for (r, _) in line_links {
        boundaries.push(r.start.min(line.len()));
        boundaries.push(r.end.min(line.len()));
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut out = Vec::new();
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        let Some(slice) = line.get(start..end) else {
            continue;
        };

        let base_syn = syntax_spans
            .iter()
            .find(|(r, _)| r.start <= start && end <= r.end)
            .map(|(_, s)| *s)
            .unwrap_or_default();

        let emphasized = emph_ranges
            .iter()
            .find(|(r, _)| r.start <= start && end <= r.end)
            .is_some_and(|(_, e)| *e);

        let link = line_links
            .iter()
            .find(|(r, _)| r.start <= start && end <= r.end)
            .map(|(_, t)| t.clone());

        let mut style = base_syn;
        if emphasized {
            style = style.bg(word_bg).fg(word_fg).add_modifier(Modifier::BOLD);
        } else {
            style = style.bg(line_bg);
            if matches!(style.fg, None | Some(Color::Reset) | Some(Color::Black)) {
                style = style.fg(DIFF_PLAIN_FG);
            }
        }
        if link.is_some() {
            style = style.add_modifier(Modifier::UNDERLINED);
        }

        out.push(StyledSeg {
            text: slice.to_string(),
            style,
            link,
        });
    }

    out
}

fn convert_syntect_style(syn: SyntectStyle) -> Style {
    let mut style = Style::default();

    let fg = syn.foreground;
    if fg.a == 0 {
        let color = match fg.r {
            0x00 => Some(Color::Indexed(0)),
            0x01 => Some(Color::Indexed(1)),
            0x02 => Some(Color::Indexed(2)),
            0x03 => Some(Color::Indexed(3)),
            0x04 => Some(Color::Indexed(4)),
            0x05 => Some(Color::Indexed(5)),
            0x06 => Some(Color::Indexed(6)),
            0x07 => Some(Color::Reset),
            n @ 0x08..=0x0F => Some(Color::Indexed(n)),
            _ => Some(Color::Reset),
        };
        if let Some(c) = color
            && c != Color::Reset
        {
            style = style.fg(c);
        }
    } else if fg.a > 1 {
        style = style.fg(Color::Rgb(fg.r, fg.g, fg.b));
    }

    if syn.font_style.contains(FontStyle::BOLD) {
        style = style.add_modifier(Modifier::BOLD);
    }
    if syn.font_style.contains(FontStyle::ITALIC) {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if syn.font_style.contains(FontStyle::UNDERLINE) {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    style
}

fn strip_newline(s: &str) -> &str {
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .or_else(|| s.strip_suffix('\r'))
        .unwrap_or(s)
}
