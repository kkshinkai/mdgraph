use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use unicode_width::UnicodeWidthStr;

use crate::tui::data::{ChangeKind, TabKind, TuiDoc, TuiTag};
use crate::tui::{App, FocusPane};

const ACTIVE_BORDER: Color = Color::Cyan;
const INACTIVE_BORDER: Color = Color::DarkGray;
const SELECTED_BG: Color = Color::Rgb(26, 42, 60);
const UNSELECTED_TITLE_FG: Color = Color::White;
const SELECTED_TITLE_FG: Color = Color::Cyan;
const UNSELECTED_DESC_FG: Color = Color::Rgb(132, 141, 151);
const SELECTED_DESC_FG: Color = Color::Rgb(210, 218, 228);

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .split(area);

    app.layout.tab_bar_rect = chunks[0];
    draw_top_nav(frame, app, chunks[0]);

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(chunks[1]);

    app.layout.left_pane_rect = panes[0];
    app.layout.right_pane_rect = panes[1];

    draw_left_pane(frame, app, panes[0]);
    draw_right_pane(frame, app, panes[1]);
    draw_status_bar(frame, app, chunks[2]);
}

fn draw_top_nav(frame: &mut Frame, app: &mut App, area: Rect) {
    app.layout.nav_back_btn = None;
    app.layout.nav_forward_btn = None;
    app.layout.nav_pills.clear();

    let max_cols = area.width as usize;
    if app.dataset.tabs.is_empty() || max_cols < 16 {
        return;
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor_x = area.x;

    spans.push(Span::raw(" "));
    cursor_x += 1;

    // Left side: All, Tags, and the active/pinned #tag (if any).
    let mut visible_tab_indices = vec![0usize];
    if app.dataset.tabs.len() > 1 {
        visible_tab_indices.push(1usize);
    }
    if let Some(tag_tab_idx) = app.pinned_tag_tab
        && tag_tab_idx >= 2
        && tag_tab_idx < app.dataset.tabs.len()
    {
        visible_tab_indices.push(tag_tab_idx);
    }

    let right_nav_width = 8u16; // " ← │ → " + 1 trailing space
    let right_x = (area.x + area.width).saturating_sub(right_nav_width);

    for (pos_i, &tab_idx) in visible_tab_indices.iter().enumerate() {
        let tab = &app.dataset.tabs[tab_idx];
        let is_active = app.active_tab == tab_idx;
        let dirty = if tab.has_changes { "*" } else { "" };

        let label = match &tab.kind {
            TabKind::All => format!(" All ({}){} ", tab.doc_indices.len(), dirty),
            TabKind::Tags => format!(" Tags ({}){} ", app.dataset.tags.len(), dirty),
            TabKind::Tag(name) => {
                let caret = if is_active { " ▾" } else { "" };
                format!(" #{name} ({}){dirty}{caret} ", tab.doc_indices.len())
            }
        };

        let sep_w = if pos_i > 0 { 3u16 } else { 0u16 };
        let w = UnicodeWidthStr::width(label.as_str()) as u16;
        if cursor_x + sep_w + w + 1 > right_x {
            break;
        }

        if pos_i > 0 {
            spans.push(Span::styled(" │ ", Style::default().fg(Color::DarkGray)));
            cursor_x += 3;
        }

        let style = if is_active {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else if tab.has_changes {
            Style::default().fg(Color::Yellow)
        } else {
            Style::default().fg(Color::Gray)
        };

        spans.push(Span::styled(label, style));
        app.layout
            .nav_pills
            .push((Rect::new(cursor_x, area.y, w, 1), tab_idx));
        cursor_x += w;
    }

    // Spacer pushing Back (`←`) and Forward (`→`) cleanly to the right end of the top bar.
    if right_x > cursor_x {
        spans.push(Span::raw(" ".repeat((right_x - cursor_x) as usize)));
    }

    let back_style = if app.can_go_back() {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let fwd_style = if app.can_go_forward() {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    spans.push(Span::styled(" ← ", back_style));
    spans.push(Span::styled("│", Style::default().fg(Color::DarkGray)));
    spans.push(Span::styled(" → ", fwd_style));
    spans.push(Span::raw(" "));

    app.layout.nav_back_btn = Some(Rect::new(right_x, area.y, 3, 1));
    app.layout.nav_forward_btn = Some(Rect::new(right_x + 4, area.y, 3, 1));

    let rule = "─".repeat(max_cols);
    let bar = Paragraph::new(vec![
        Line::from(spans),
        Line::from(Span::styled(rule, Style::default().fg(Color::DarkGray))),
    ]);
    frame.render_widget(bar, area);
}

fn draw_left_pane(frame: &mut Frame, app: &mut App, area: Rect) {
    app.layout.left_card_ranges.clear();
    app.layout.left_v_scrollbar = None;

    let focused = app.focus == FocusPane::Left;
    let border_color = if focused {
        ACTIVE_BORDER
    } else {
        INACTIVE_BORDER
    };

    let tab = &app.dataset.tabs[app.active_tab];
    let title = match &tab.kind {
        TabKind::All => " Documents (recent first) ".to_string(),
        TabKind::Tags => " Select a tag ".to_string(),
        TabKind::Tag(name) => format!(" #{name} "),
    };

    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(if focused { Color::Cyan } else { Color::Gray })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));

    let inner = block.inner(area);
    let inner_width = inner.width as usize;
    let inner_height = inner.height as usize;
    app.layout.left_inner_rect = inner;

    let selected_idx = app.current_list_selected();
    let mut all_lines: Vec<Line<'static>> = Vec::new();
    let mut card_ranges: Vec<Range<usize>> = Vec::new();

    match &tab.kind {
        TabKind::Tags => {
            for (i, tag) in app.dataset.tags.iter().enumerate() {
                let start = all_lines.len();
                let card_lines = build_tag_card_lines(tag, i == selected_idx, inner_width);
                let content_end = start + card_lines.len().saturating_sub(1);
                all_lines.extend(card_lines);
                card_ranges.push(start..content_end.max(start + 1));
            }
        }
        TabKind::All | TabKind::Tag(_) => {
            for (i, &doc_idx) in tab.doc_indices.iter().enumerate() {
                let start = all_lines.len();
                let card_lines = build_doc_card_lines(
                    &app.dataset.docs[doc_idx],
                    i == selected_idx,
                    inner_width,
                );
                let content_end = start + card_lines.len().saturating_sub(1);
                all_lines.extend(card_lines);
                card_ranges.push(start..content_end.max(start + 1));
            }
        }
    }

    if card_ranges.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  (no documents)",
            Style::default().fg(Color::DarkGray),
        )))
        .block(block);
        frame.render_widget(empty, area);
        return;
    }

    if app.ensure_selected_card_visible {
        if let Some(sel_range) = card_ranges.get(selected_idx) {
            let cur_scroll = app.current_left_scroll();
            // Include 1 spacer line below the card when scrolling down.
            let card_bottom = (sel_range.end + 1).min(all_lines.len());
            if sel_range.start < cur_scroll {
                app.set_current_left_scroll(sel_range.start);
            } else if card_bottom > cur_scroll + inner_height {
                app.set_current_left_scroll(card_bottom.saturating_sub(inner_height));
            }
        }
        app.ensure_selected_card_visible = false;
    }

    let total_lines = all_lines.len();
    let max_left_scroll = total_lines.saturating_sub(inner_height);
    app.layout.last_max_left_scroll = max_left_scroll;
    if app.current_left_scroll() > max_left_scroll {
        app.set_current_left_scroll(max_left_scroll);
    }
    let scroll_y = app.current_left_scroll();
    app.layout.left_card_ranges = card_ranges;

    let visible: Vec<Line<'static>> = all_lines
        .into_iter()
        .skip(scroll_y)
        .take(inner_height)
        .collect();
    frame.render_widget(Paragraph::new(visible).block(block), area);

    if total_lines > inner_height && area.height > 2 {
        let v_area = area.inner(Margin {
            vertical: 1,
            horizontal: 0,
        });
        app.layout.left_v_scrollbar = Some(Rect::new(
            area.x + area.width.saturating_sub(1),
            v_area.y,
            1,
            v_area.height,
        ));
        let mut sb_state =
            ScrollbarState::new(max_left_scroll.saturating_add(1)).position(scroll_y);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None);
        frame.render_stateful_widget(scrollbar, v_area, &mut sb_state);
    }
}

fn build_doc_card_lines(doc: &TuiDoc, selected: bool, width: usize) -> Vec<Line<'static>> {
    let row_bg = selected.then_some(SELECTED_BG);
    let left_bar = if selected { "▎ " } else { "  " };
    let mut bar_style = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD);

    let mut title_style = Style::default()
        .fg(if selected {
            SELECTED_TITLE_FG
        } else {
            UNSELECTED_TITLE_FG
        })
        .add_modifier(Modifier::BOLD);
    if doc.status == ChangeKind::Deleted {
        title_style = title_style.fg(Color::Rgb(248, 81, 73));
    }

    let mut disambig_style = Style::default().fg(Color::DarkGray);
    let mut badge_style = status_style(doc.status).add_modifier(Modifier::BOLD);

    if let Some(bg) = row_bg {
        bar_style = bar_style.bg(bg);
        title_style = title_style.bg(bg);
        disambig_style = disambig_style.bg(bg);
        badge_style = badge_style.bg(bg);
    }

    let disambig_str = doc
        .disambiguator
        .as_ref()
        .map(|d| format!("  {d}"))
        .unwrap_or_default();
    let badge_str = if doc.status.is_changed() {
        format!(" [{}]", doc.status.badge())
    } else {
        String::new()
    };

    let used = UnicodeWidthStr::width(left_bar)
        + UnicodeWidthStr::width(doc.short_title.as_str())
        + UnicodeWidthStr::width(disambig_str.as_str())
        + UnicodeWidthStr::width(badge_str.as_str());
    let trail_pad = width.saturating_sub(used);

    let mut header_spans = vec![
        Span::styled(left_bar.to_string(), bar_style),
        Span::styled(doc.short_title.clone(), title_style),
    ];
    if !disambig_str.is_empty() {
        header_spans.push(Span::styled(disambig_str, disambig_style));
    }
    if !badge_str.is_empty() {
        header_spans.push(Span::styled(badge_str, badge_style));
    }
    if let Some(bg) = row_bg
        && trail_pad > 0
    {
        header_spans.push(Span::styled(" ".repeat(trail_pad), Style::default().bg(bg)));
    }

    let mut lines = vec![Line::from(header_spans)];

    let desc_avail = width.saturating_sub(4).max(14);
    let mut desc_style = if selected {
        Style::default().fg(SELECTED_DESC_FG)
    } else {
        Style::default()
            .fg(UNSELECTED_DESC_FG)
            .add_modifier(Modifier::DIM)
    };
    if let Some(bg) = row_bg {
        desc_style = desc_style.bg(bg);
    }

    for dline in textwrap::wrap(&doc.description, desc_avail) {
        let body = dline.into_owned();
        let body_w = UnicodeWidthStr::width(body.as_str());
        let pad = width.saturating_sub(2 + body_w);
        let mut row = vec![
            Span::styled(left_bar.to_string(), bar_style),
            Span::styled(body, desc_style),
        ];
        if let Some(bg) = row_bg
            && pad > 0
        {
            row.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
        }
        lines.push(Line::from(row));
    }

    lines.push(Line::from(""));
    lines
}

fn build_tag_card_lines(tag: &TuiTag, selected: bool, width: usize) -> Vec<Line<'static>> {
    let row_bg = selected.then_some(SELECTED_BG);
    let left_bar = if selected { "▎ " } else { "  " };
    let sub_split = tag.name.split_once('/');
    let indent = if sub_split.is_some() { "  " } else { "" };

    let mut bar_style = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD);
    let mut prefix_style = Style::default().fg(if selected {
        SELECTED_DESC_FG
    } else {
        Color::DarkGray
    });
    let mut name_style = Style::default()
        .fg(if selected {
            SELECTED_TITLE_FG
        } else {
            UNSELECTED_TITLE_FG
        })
        .add_modifier(Modifier::BOLD);
    let mut count_style = Style::default().fg(Color::DarkGray);
    let mut changed_style = Style::default().fg(Color::Yellow);

    if let Some(bg) = row_bg {
        bar_style = bar_style.bg(bg);
        prefix_style = prefix_style.bg(bg);
        name_style = name_style.bg(bg);
        count_style = count_style.bg(bg);
        changed_style = changed_style.bg(bg);
    }

    let count_label = format!("  {} docs", tag.doc_count);
    let changed_label = if tag.changed_count > 0 {
        format!(" ({} uncommitted)", tag.changed_count)
    } else {
        String::new()
    };

    let used = UnicodeWidthStr::width(left_bar)
        + indent.len()
        + 1
        + UnicodeWidthStr::width(tag.name.as_str())
        + UnicodeWidthStr::width(count_label.as_str())
        + UnicodeWidthStr::width(changed_label.as_str());
    let pad = width.saturating_sub(used);

    let mut header = vec![Span::styled(left_bar.to_string(), bar_style)];
    if !indent.is_empty() {
        header.push(Span::styled(indent.to_string(), prefix_style));
    }
    match sub_split {
        Some((parent, child)) => {
            header.push(Span::styled(format!("#{parent}/"), prefix_style));
            header.push(Span::styled(child.to_string(), name_style));
        }
        None => {
            header.push(Span::styled(format!("#{}", tag.name), name_style));
        }
    }
    header.push(Span::styled(count_label, count_style));
    if !changed_label.is_empty() {
        header.push(Span::styled(changed_label, changed_style));
    }
    if let Some(bg) = row_bg
        && pad > 0
    {
        header.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }

    let mut lines = vec![Line::from(header)];
    let desc_avail = width.saturating_sub(4 + indent.len()).max(14);
    let mut desc_style = if selected {
        Style::default().fg(SELECTED_DESC_FG)
    } else {
        Style::default()
            .fg(UNSELECTED_DESC_FG)
            .add_modifier(Modifier::DIM)
    };
    if let Some(bg) = row_bg {
        desc_style = desc_style.bg(bg);
    }

    for dline in textwrap::wrap(&tag.description, desc_avail) {
        let body = format!("{indent}{dline}");
        let body_w = UnicodeWidthStr::width(body.as_str());
        let dpad = width.saturating_sub(2 + body_w);
        let mut row = vec![
            Span::styled(left_bar.to_string(), bar_style),
            Span::styled(body, desc_style),
        ];
        if let Some(bg) = row_bg
            && dpad > 0
        {
            row.push(Span::styled(" ".repeat(dpad), Style::default().bg(bg)));
        }
        lines.push(Line::from(row));
    }

    lines.push(Line::from(""));
    lines
}

fn draw_right_pane(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Right;
    let border_color = if focused {
        ACTIVE_BORDER
    } else {
        INACTIVE_BORDER
    };

    let inner_width = area.width.saturating_sub(2) as usize;
    let inner_height = area.height.saturating_sub(2) as usize;
    app.layout.right_inner_rect = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );

    if let Some(frag) = app.pending_anchor.take() {
        let anchor_row = app
            .ensure_wrapped_current(inner_width)
            .heading_visual_rows
            .get(&frag)
            .copied();
        if let Some(vrow) = anchor_row {
            app.doc_scroll = vrow;
        }
    }

    let (title_path, status) = app.active_document_header();
    let (total_lines, max_h_scroll) = {
        let wrapped = app.ensure_wrapped_current(inner_width);
        (wrapped.lines.len(), wrapped.max_h_scroll)
    };
    if app.doc_h_scroll > max_h_scroll {
        app.doc_h_scroll = max_h_scroll;
        let _ = app.ensure_wrapped_current(inner_width);
    }

    let max_scroll = total_lines.saturating_sub(inner_height);
    if app.doc_scroll > max_scroll {
        app.doc_scroll = max_scroll;
    }
    let scroll = app.doc_scroll;
    let h_scroll = app.doc_h_scroll;

    let mut title_spans = vec![Span::styled(
        format!(" {title_path} "),
        Style::default()
            .fg(if focused { Color::Cyan } else { Color::White })
            .add_modifier(Modifier::BOLD),
    )];
    if let Some(label) = status.label() {
        title_spans.push(Span::styled(
            format!("[{label}] "),
            status_style(status).add_modifier(Modifier::BOLD),
        ));
    }

    let mut right_meta = Vec::new();
    let mut h_prev_w = 0u16;
    let mut h_label_w = 0u16;
    let mut h_next_w = 0u16;
    if max_h_scroll > 0 {
        let prev_s = " ◂ ";
        let mid_s = format!("{h_scroll}/{max_h_scroll}");
        let next_s = " ▸ ";
        h_prev_w = UnicodeWidthStr::width(prev_s) as u16;
        h_label_w = UnicodeWidthStr::width(mid_s.as_str()) as u16;
        h_next_w = UnicodeWidthStr::width(next_s) as u16;

        right_meta.push(Span::styled(
            prev_s,
            Style::default()
                .fg(if h_scroll > 0 {
                    Color::Cyan
                } else {
                    Color::DarkGray
                })
                .add_modifier(Modifier::BOLD),
        ));
        right_meta.push(Span::styled(
            mid_s,
            Style::default().fg(if h_scroll > 0 {
                Color::Cyan
            } else {
                Color::Gray
            }),
        ));
        right_meta.push(Span::styled(
            next_s,
            Style::default()
                .fg(if h_scroll < max_h_scroll {
                    Color::Cyan
                } else {
                    Color::DarkGray
                })
                .add_modifier(Modifier::BOLD),
        ));
    }
    let pos_str = format!(" {}/{} ", (scroll + 1).min(total_lines.max(1)), total_lines);
    let pos_w = UnicodeWidthStr::width(pos_str.as_str()) as u16;
    right_meta.push(Span::styled(pos_str, Style::default().fg(Color::DarkGray)));

    app.layout.h_prev_btn = None;
    app.layout.h_next_btn = None;
    app.layout.right_h_scrollbar = None;
    app.layout.right_v_scrollbar = None;
    app.layout.last_max_v_scroll = max_scroll;
    app.layout.last_max_h_scroll = max_h_scroll;

    if max_h_scroll > 0 && area.width > pos_w + h_prev_w + h_label_w + h_next_w + 4 {
        let right_edge = area.x + area.width - 1;
        let next_x = right_edge - pos_w - h_next_w;
        let prev_x = next_x - h_label_w - h_prev_w;
        app.layout.h_prev_btn = Some(Rect::new(prev_x, area.y, h_prev_w, 1));
        app.layout.h_next_btn = Some(Rect::new(next_x, area.y, h_next_w, 1));
    }

    let block = Block::default()
        .title_top(Line::from(title_spans))
        .title_top(Line::from(right_meta).right_aligned())
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));

    let visible_slice: Vec<Line<'static>> = app
        .ensure_wrapped_current(inner_width)
        .lines
        .iter()
        .skip(scroll)
        .take(inner_height)
        .cloned()
        .collect();

    let paragraph = Paragraph::new(visible_slice).block(block);
    frame.render_widget(paragraph, area);

    if total_lines > inner_height && area.height > 2 {
        let v_area = area.inner(Margin {
            vertical: 1,
            horizontal: 0,
        });
        app.layout.right_v_scrollbar = Some(Rect::new(
            area.x + area.width.saturating_sub(1),
            v_area.y,
            1,
            v_area.height,
        ));
        let mut sb_state = ScrollbarState::new(max_scroll.saturating_add(1)).position(scroll);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None);
        frame.render_stateful_widget(scrollbar, v_area, &mut sb_state);
    }

    if max_h_scroll > 0 && area.width > 4 {
        let h_area = area.inner(Margin {
            vertical: 0,
            horizontal: 1,
        });
        app.layout.right_h_scrollbar = Some(Rect::new(
            h_area.x,
            area.y + area.height.saturating_sub(1),
            h_area.width,
            1,
        ));
        let mut h_sb_state = ScrollbarState::new(max_h_scroll.saturating_add(1)).position(h_scroll);
        let h_scrollbar = Scrollbar::new(ScrollbarOrientation::HorizontalBottom)
            .thumb_style(Style::default().fg(Color::Cyan))
            .track_style(Style::default().fg(Color::DarkGray));
        frame.render_stateful_widget(h_scrollbar, h_area, &mut h_sb_state);
    }
}

fn draw_status_bar(frame: &mut Frame, app: &App, area: Rect) {
    let (left_info, left_color) = if let Some(err) = &app.reload_error {
        (format!(" reload paused: {err}"), Color::Rgb(248, 81, 73))
    } else {
        match &app.dataset.base_label {
            Some(base) => {
                if app.dataset.total_changed_docs == 0 && !app.dataset.config_status.is_changed() {
                    (format!(" diff vs {base}: clean"), Color::Cyan)
                } else {
                    (
                        format!(
                            " diff vs {base}: {} uncommitted doc(s)",
                            app.dataset.total_changed_docs
                        ),
                        Color::Cyan,
                    )
                }
            }
            None => (" no git baseline".to_string(), Color::Cyan),
        }
    };

    let hints = "click link/nav/←→  Shift+wheel or scrollbar/◂▸: h-scroll  [/]: back/fwd  n/N: diff  r: reload  q: quit ";

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(16), Constraint::Length(hints.len() as u16)])
        .split(area);

    frame.render_widget(
        Paragraph::new(Span::styled(left_info, Style::default().fg(left_color))),
        cols[0],
    );
    frame.render_widget(
        Paragraph::new(Span::styled(hints, Style::default().fg(Color::DarkGray))).right_aligned(),
        cols[1],
    );
}

fn status_style(status: ChangeKind) -> Style {
    match status {
        ChangeKind::Unchanged => Style::default().fg(Color::DarkGray),
        ChangeKind::Modified => Style::default().fg(Color::Yellow),
        ChangeKind::Added => Style::default().fg(Color::Rgb(63, 185, 80)),
        ChangeKind::Deleted => Style::default().fg(Color::Rgb(248, 81, 73)),
    }
}
