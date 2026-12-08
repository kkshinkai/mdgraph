pub mod data;
pub mod highlight;
pub mod ui;
pub mod watch;

use std::collections::{HashMap, HashSet};
use std::io::{self, IsTerminal};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use ratatui::layout::{Position, Rect};

use crate::config::LoadedConfig;
use crate::tui::data::{ChangeKind, TabKind, TuiDataset};
use crate::tui::highlight::{
    DocLinkContext, Highlighter, LinkTarget, PreparedDocument, WrappedDocument,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DocCacheKey {
    Config,
    Doc(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NavSnapshot {
    active_tab: usize,
    pinned_tag_tab: Option<usize>,
    selected_idx: usize,
    left_scroll_y: usize,
    doc_scroll: usize,
    doc_h_scroll: usize,
}

#[derive(Debug, Default)]
pub struct HitLayout {
    pub tab_bar_rect: Rect,
    pub nav_back_btn: Option<Rect>,
    pub nav_forward_btn: Option<Rect>,
    pub nav_pills: Vec<(Rect, usize)>,
    pub left_pane_rect: Rect,
    pub left_inner_rect: Rect,
    pub left_card_ranges: Vec<Range<usize>>,
    pub left_v_scrollbar: Option<Rect>,
    pub last_max_left_scroll: usize,
    pub right_pane_rect: Rect,
    pub right_inner_rect: Rect,
    pub h_prev_btn: Option<Rect>,
    pub h_next_btn: Option<Rect>,
    pub right_h_scrollbar: Option<Rect>,
    pub right_v_scrollbar: Option<Rect>,
    pub last_max_v_scroll: usize,
    pub last_max_h_scroll: usize,
}

#[derive(Debug, Clone, Copy)]
enum DragTarget {
    LeftVerticalScrollbar,
    HorizontalScrollbar,
    VerticalScrollbar,
    RightClick {
        start_col: u16,
        start_row: u16,
        moved: bool,
    },
}

pub struct App {
    pub root_dir: PathBuf,
    explicit_config: Option<PathBuf>,
    cwd: PathBuf,
    base_rev: String,
    watched_globs: (Vec<String>, Vec<String>),
    pub dataset: TuiDataset,
    pub reload_error: Option<String>,
    governed_paths: HashSet<String>,
    pub active_tab: usize,
    pub pinned_tag_tab: Option<usize>,
    pub focus: FocusPane,
    selected_indices: Vec<usize>,
    left_scrolls: Vec<usize>,
    pub ensure_selected_card_visible: bool,
    pub doc_scroll: usize,
    pub doc_h_scroll: usize,
    pub pending_anchor: Option<String>,
    back_stack: Vec<NavSnapshot>,
    forward_stack: Vec<NavSnapshot>,
    highlighter: Highlighter,
    prepared_cache: HashMap<DocCacheKey, PreparedDocument>,
    wrapped_cache: Option<(DocCacheKey, usize, usize, WrappedDocument)>,
    last_right_height: usize,
    pub layout: HitLayout,
    drag_target: Option<DragTarget>,
}

impl App {
    pub fn new(
        loaded: LoadedConfig,
        explicit_config: Option<PathBuf>,
        cwd: PathBuf,
        base_rev: String,
    ) -> Result<Self> {
        let root_dir = loaded.root_dir.clone();
        let watched_globs = (loaded.config.include.clone(), loaded.config.exclude.clone());
        let dataset = TuiDataset::load(&loaded, &cwd, &base_rev)?;
        let governed_paths: HashSet<String> =
            dataset.docs.iter().map(|d| d.rel_path.clone()).collect();
        let tab_count = dataset.tabs.len();

        Ok(Self {
            root_dir,
            explicit_config,
            cwd,
            base_rev,
            watched_globs,
            dataset,
            reload_error: None,
            governed_paths,
            active_tab: 0,
            pinned_tag_tab: None,
            focus: FocusPane::Left,
            selected_indices: vec![0; tab_count],
            left_scrolls: vec![0; tab_count],
            ensure_selected_card_visible: true,
            doc_scroll: 0,
            doc_h_scroll: 0,
            pending_anchor: None,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            highlighter: Highlighter::new(),
            prepared_cache: HashMap::new(),
            wrapped_cache: None,
            last_right_height: 24,
            layout: HitLayout::default(),
            drag_target: None,
        })
    }

    /// Reloads configuration, governed documents, and Git baseline diff while preserving
    /// active tabs, scroll positions, and navigation history. Returns `Some(LoadedConfig)`
    /// when `include`/`exclude` globs changed so the file watcher can rebind its watches.
    /// If a mid-save syntax error occurs, keeps the existing dataset and records `reload_error`.
    pub fn reload(&mut self) -> Option<LoadedConfig> {
        let loaded = match LoadedConfig::load(self.explicit_config.as_deref(), &self.cwd) {
            Ok(cfg) => cfg,
            Err(err) => {
                self.reload_error = Some(first_error_line(&err));
                return None;
            }
        };
        let new_dataset = match TuiDataset::load(&loaded, &self.cwd, &self.base_rev) {
            Ok(ds) => ds,
            Err(err) => {
                self.reload_error = Some(first_error_line(&err));
                return None;
            }
        };

        self.reload_error = None;

        // Snapshot per-tab selection identity and scroll positions before swapping datasets.
        let prev_tab_titles: Vec<String> =
            self.dataset.tabs.iter().map(|t| t.title.clone()).collect();
        let prev_active_title = prev_tab_titles.get(self.active_tab).cloned();
        let prev_pinned_title = self
            .pinned_tag_tab
            .and_then(|i| prev_tab_titles.get(i))
            .cloned();
        let prev_doc_scroll = self.doc_scroll;
        let prev_doc_h_scroll = self.doc_h_scroll;

        let mut prev_tab_states: HashMap<String, (Option<String>, usize, usize)> =
            HashMap::with_capacity(self.dataset.tabs.len());
        for (tab_i, tab) in self.dataset.tabs.iter().enumerate() {
            let sel_idx = self.selected_indices.get(tab_i).copied().unwrap_or(0);
            let scroll_y = self.left_scrolls.get(tab_i).copied().unwrap_or(0);
            let item_key = match tab.kind {
                TabKind::Tags => self.dataset.tags.get(sel_idx).map(|t| t.name.clone()),
                TabKind::All | TabKind::Tag(_) => tab
                    .doc_indices
                    .get(sel_idx)
                    .and_then(|&di| self.dataset.docs.get(di))
                    .map(|d| d.rel_path.clone()),
            };
            prev_tab_states.insert(tab.title.clone(), (item_key, sel_idx, scroll_y));
        }

        let new_title_to_idx: HashMap<&str, usize> = new_dataset
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| (t.title.as_str(), i))
            .collect();

        let remap_stack = |stack: &[NavSnapshot]| -> Vec<NavSnapshot> {
            stack
                .iter()
                .filter_map(|snap| {
                    let old_title = prev_tab_titles.get(snap.active_tab)?;
                    let &new_tab = new_title_to_idx.get(old_title.as_str())?;
                    let new_pinned = snap
                        .pinned_tag_tab
                        .and_then(|pi| prev_tab_titles.get(pi))
                        .and_then(|pt| new_title_to_idx.get(pt.as_str()).copied())
                        .filter(|&pi| matches!(new_dataset.tabs[pi].kind, TabKind::Tag(_)));
                    let max_len = match new_dataset.tabs[new_tab].kind {
                        TabKind::Tags => new_dataset.tags.len(),
                        TabKind::All | TabKind::Tag(_) => {
                            new_dataset.tabs[new_tab].doc_indices.len()
                        }
                    };
                    Some(NavSnapshot {
                        active_tab: new_tab,
                        pinned_tag_tab: new_pinned,
                        selected_idx: snap.selected_idx.min(max_len.saturating_sub(1)),
                        left_scroll_y: snap.left_scroll_y,
                        doc_scroll: snap.doc_scroll,
                        doc_h_scroll: snap.doc_h_scroll,
                    })
                })
                .collect()
        };

        let remapped_back = remap_stack(&self.back_stack);
        let remapped_forward = remap_stack(&self.forward_stack);

        self.root_dir = loaded.root_dir.clone();
        self.dataset = new_dataset;
        self.governed_paths = self
            .dataset
            .docs
            .iter()
            .map(|d| d.rel_path.clone())
            .collect();

        let tab_count = self.dataset.tabs.len();
        self.selected_indices = vec![0; tab_count];
        self.left_scrolls = vec![0; tab_count];
        self.prepared_cache.clear();
        self.wrapped_cache = None;
        self.back_stack = remapped_back;
        self.forward_stack = remapped_forward;

        for (new_i, tab) in self.dataset.tabs.iter().enumerate() {
            if let Some((maybe_key, old_sel, old_scroll)) = prev_tab_states.get(&tab.title) {
                self.left_scrolls[new_i] = *old_scroll;
                let max_sel = match tab.kind {
                    TabKind::Tags => self.dataset.tags.len().saturating_sub(1),
                    TabKind::All | TabKind::Tag(_) => tab.doc_indices.len().saturating_sub(1),
                };
                let matched_pos = maybe_key.as_deref().and_then(|key| match tab.kind {
                    TabKind::Tags => self.dataset.tags.iter().position(|t| t.name == key),
                    TabKind::All | TabKind::Tag(_) => tab
                        .doc_indices
                        .iter()
                        .position(|&di| self.dataset.docs[di].rel_path == key),
                });
                self.selected_indices[new_i] =
                    matched_pos.unwrap_or_else(|| (*old_sel).min(max_sel));
            }
        }

        self.pinned_tag_tab = prev_pinned_title.and_then(|title| {
            self.dataset
                .tabs
                .iter()
                .position(|t| t.title == title && matches!(t.kind, TabKind::Tag(_)))
        });

        if let Some(title) = prev_active_title
            && let Some(pos) = self.dataset.tabs.iter().position(|t| t.title == title)
        {
            self.active_tab = pos;
        } else {
            self.active_tab = 0;
        }

        self.doc_scroll = prev_doc_scroll;
        self.doc_h_scroll = prev_doc_h_scroll;

        let next_globs = (loaded.config.include.clone(), loaded.config.exclude.clone());
        if next_globs != self.watched_globs {
            self.watched_globs = next_globs;
            Some(loaded)
        } else {
            None
        }
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    fn snapshot_nav(&self) -> NavSnapshot {
        NavSnapshot {
            active_tab: self.active_tab,
            pinned_tag_tab: self.pinned_tag_tab,
            selected_idx: self.current_list_selected(),
            left_scroll_y: self.current_left_scroll(),
            doc_scroll: self.doc_scroll,
            doc_h_scroll: self.doc_h_scroll,
        }
    }

    fn restore_nav(&mut self, snap: NavSnapshot) {
        if snap.active_tab < self.dataset.tabs.len() {
            self.active_tab = snap.active_tab;
            self.pinned_tag_tab = snap.pinned_tag_tab.filter(|&i| i < self.dataset.tabs.len());
            let max_sel = self.current_list_len().saturating_sub(1);
            self.selected_indices[self.active_tab] = snap.selected_idx.min(max_sel);
            self.left_scrolls[self.active_tab] = snap.left_scroll_y;
            self.ensure_selected_card_visible = false;
            self.doc_scroll = snap.doc_scroll;
            self.doc_h_scroll = snap.doc_h_scroll;
            self.pending_anchor = None;
        }
    }

    fn push_history(&mut self, prev: NavSnapshot) {
        let same_target =
            prev.active_tab == self.active_tab && prev.selected_idx == self.current_list_selected();
        if same_target && prev.doc_scroll == self.doc_scroll {
            return;
        }
        if self.back_stack.len() >= 128 {
            self.back_stack.remove(0);
        }
        self.back_stack.push(prev);
        self.forward_stack.clear();
    }

    pub fn go_back(&mut self) {
        if let Some(prev) = self.back_stack.pop() {
            let cur = self.snapshot_nav();
            self.forward_stack.push(cur);
            self.restore_nav(prev);
        }
    }

    pub fn go_forward(&mut self) {
        if let Some(next) = self.forward_stack.pop() {
            let cur = self.snapshot_nav();
            self.back_stack.push(cur);
            self.restore_nav(next);
        }
    }

    pub fn current_list_len(&self) -> usize {
        match &self.dataset.tabs[self.active_tab].kind {
            TabKind::Tags => self.dataset.tags.len(),
            TabKind::All | TabKind::Tag(_) => self.dataset.tabs[self.active_tab].doc_indices.len(),
        }
    }

    pub fn current_list_selected(&self) -> usize {
        self.selected_indices
            .get(self.active_tab)
            .copied()
            .unwrap_or(0)
    }

    pub fn current_left_scroll(&self) -> usize {
        self.left_scrolls.get(self.active_tab).copied().unwrap_or(0)
    }

    pub fn set_current_left_scroll(&mut self, val: usize) {
        if let Some(slot) = self.left_scrolls.get_mut(self.active_tab) {
            *slot = val;
        }
    }

    fn selected_doc_index(&self) -> Option<usize> {
        let tab = &self.dataset.tabs[self.active_tab];
        match tab.kind {
            TabKind::Tags => None,
            TabKind::All | TabKind::Tag(_) => {
                let sel = self.current_list_selected();
                tab.doc_indices.get(sel).copied()
            }
        }
    }

    fn active_cache_key(&self) -> Option<DocCacheKey> {
        match self.dataset.tabs[self.active_tab].kind {
            TabKind::Tags => Some(DocCacheKey::Config),
            TabKind::All | TabKind::Tag(_) => self.selected_doc_index().map(DocCacheKey::Doc),
        }
    }

    pub fn active_document_header(&self) -> (String, ChangeKind) {
        match self.dataset.tabs[self.active_tab].kind {
            TabKind::Tags => (
                self.dataset.config_display_path.clone(),
                self.dataset.config_status,
            ),
            TabKind::All | TabKind::Tag(_) => match self.selected_doc_index() {
                Some(idx) => {
                    let d = &self.dataset.docs[idx];
                    (d.display_path.clone(), d.status)
                }
                None => ("(none)".to_string(), ChangeKind::Unchanged),
            },
        }
    }

    pub fn ensure_wrapped_current(&mut self, inner_width: usize) -> &WrappedDocument {
        let width = inner_width.max(16);
        let h_scroll = self.doc_h_scroll;
        let Some(key) = self.active_cache_key() else {
            self.wrapped_cache = Some((
                DocCacheKey::Config,
                width,
                h_scroll,
                WrappedDocument {
                    lines: Vec::new(),
                    row_links: Vec::new(),
                    heading_visual_rows: HashMap::new(),
                    diff_row_offsets: Vec::new(),
                    max_h_scroll: 0,
                },
            ));
            return &self.wrapped_cache.as_ref().unwrap().3;
        };

        let needs_wrap = match &self.wrapped_cache {
            Some((cached_key, cached_width, cached_h, _)) => {
                *cached_key != key || *cached_width != width || *cached_h != h_scroll
            }
            None => true,
        };

        if needs_wrap {
            if !self.prepared_cache.contains_key(&key) {
                let prepared = match &key {
                    DocCacheKey::Config => self.highlighter.prepare(
                        "yaml",
                        &self.dataset.config_old_source,
                        &self.dataset.config_new_source,
                        None,
                    ),
                    DocCacheKey::Doc(idx) => {
                        let doc = &self.dataset.docs[*idx];
                        let ext = Path::new(&doc.rel_path)
                            .extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or("md");
                        let ctx = DocLinkContext {
                            doc_rel_path: &doc.rel_path,
                            repo_root: &self.root_dir,
                            governed_paths: &self.governed_paths,
                        };
                        self.highlighter
                            .prepare(ext, &doc.old_source, &doc.new_source, Some(&ctx))
                    }
                };
                self.prepared_cache.insert(key.clone(), prepared);
            }
            let prepared = self.prepared_cache.get(&key).unwrap();
            let wrapped = prepared.wrap_to_width(width, h_scroll);
            self.wrapped_cache = Some((key, width, h_scroll, wrapped));
        }

        &self.wrapped_cache.as_ref().unwrap().3
    }

    pub fn switch_tab(&mut self, next_tab: usize) {
        if next_tab >= self.dataset.tabs.len() || next_tab == self.active_tab {
            return;
        }
        let prev = self.snapshot_nav();
        self.active_tab = next_tab;
        if matches!(self.dataset.tabs[next_tab].kind, TabKind::Tag(_)) {
            self.pinned_tag_tab = Some(next_tab);
        }
        self.doc_scroll = 0;
        self.doc_h_scroll = 0;
        self.ensure_selected_card_visible = true;
        self.push_history(prev);
    }

    fn cycle_visible_nav(&mut self, forward: bool) {
        let mut pills = vec![0usize];
        if self.dataset.tabs.len() > 1 {
            pills.push(1usize);
        }
        if let Some(t) = self.pinned_tag_tab
            && t >= 2
            && t < self.dataset.tabs.len()
        {
            pills.push(t);
        }
        let cur_pos = pills
            .iter()
            .position(|&t| t == self.active_tab)
            .unwrap_or(0);
        let next_pos = if forward {
            (cur_pos + 1) % pills.len()
        } else if cur_pos == 0 {
            pills.len() - 1
        } else {
            cur_pos - 1
        };
        self.switch_tab(pills[next_pos]);
    }

    fn select_list_item(&mut self, next_idx: usize, record_history: bool) {
        let len = self.current_list_len();
        if len == 0 {
            return;
        }
        let bounded = next_idx.min(len - 1);
        if bounded == self.current_list_selected() {
            return;
        }
        let prev = self.snapshot_nav();
        self.selected_indices[self.active_tab] = bounded;
        self.doc_scroll = 0;
        self.doc_h_scroll = 0;
        self.ensure_selected_card_visible = true;
        if record_history {
            self.push_history(prev);
        }
    }

    fn move_list_by(&mut self, delta: isize, record_history: bool) {
        let len = self.current_list_len();
        if len == 0 {
            return;
        }
        let cur = self.current_list_selected() as isize;
        let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
        self.select_list_item(next, record_history);
    }

    fn scroll_left_by(&mut self, delta: isize) {
        let cur = self.current_left_scroll() as isize;
        let max_s = self.layout.last_max_left_scroll as isize;
        let next = (cur + delta).clamp(0, max_s) as usize;
        self.set_current_left_scroll(next);
    }

    fn scroll_h_by(&mut self, delta: isize) {
        let max_h = self
            .wrapped_cache
            .as_ref()
            .map(|(_, _, _, w)| w.max_h_scroll)
            .unwrap_or(0);
        let next = (self.doc_h_scroll as isize + delta).clamp(0, max_h as isize) as usize;
        self.doc_h_scroll = next;
    }

    fn enter_tag_by_index(&mut self, tag_idx: usize) {
        let Some(tag) = self.dataset.tags.get(tag_idx) else {
            return;
        };
        let name = tag.name.clone();
        if let Some(tab_pos) = self
            .dataset
            .tabs
            .iter()
            .position(|t| matches!(&t.kind, TabKind::Tag(n) if n == &name))
        {
            let prev = self.snapshot_nav();
            self.selected_indices[1] = tag_idx;
            self.active_tab = tab_pos;
            self.pinned_tag_tab = Some(tab_pos);
            self.doc_scroll = 0;
            self.doc_h_scroll = 0;
            self.ensure_selected_card_visible = true;
            self.push_history(prev);
        }
    }

    pub fn follow_link(&mut self, target: &LinkTarget) {
        let Some(target_doc_idx) = self
            .dataset
            .docs
            .iter()
            .position(|d| d.rel_path == target.rel_path)
        else {
            return;
        };

        let prev = self.snapshot_nav();

        // Stay inside the current tab if it already contains `target_doc_idx`; otherwise switch to `All`.
        let cur_tab_pos = self.dataset.tabs[self.active_tab]
            .doc_indices
            .iter()
            .position(|&idx| idx == target_doc_idx);

        if let Some(pos_in_cur) = cur_tab_pos {
            self.selected_indices[self.active_tab] = pos_in_cur;
        } else if let Some(pos_in_all) = self.dataset.tabs[0]
            .doc_indices
            .iter()
            .position(|&idx| idx == target_doc_idx)
        {
            self.active_tab = 0;
            self.selected_indices[0] = pos_in_all;
        }

        self.doc_scroll = 0;
        self.doc_h_scroll = 0;
        self.pending_anchor = target.fragment.clone().filter(|f| !f.is_empty());
        self.ensure_selected_card_visible = true;
        self.push_history(prev);
    }

    fn link_at_right_cell(&self, col: u16, row: u16) -> Option<LinkTarget> {
        let inner = self.layout.right_inner_rect;
        if col < inner.x
            || col >= inner.x + inner.width
            || row < inner.y
            || row >= inner.y + inner.height
        {
            return None;
        }
        let rel_x = col - inner.x;
        let vrow = self.doc_scroll + (row - inner.y) as usize;
        let (_, _, _, wrapped) = self.wrapped_cache.as_ref()?;
        let links = wrapped.row_links.get(vrow)?;
        links
            .iter()
            .find(|(range, _)| range.contains(&rel_x))
            .map(|(_, target)| target.clone())
    }

    fn jump_diff(&mut self, forward: bool) {
        let Some((_, _, _, wrapped)) = &self.wrapped_cache else {
            return;
        };
        if wrapped.diff_row_offsets.is_empty() {
            return;
        }
        let cur = self.doc_scroll;
        let target = if forward {
            wrapped
                .diff_row_offsets
                .iter()
                .copied()
                .find(|&row| row > cur)
                .unwrap_or(wrapped.diff_row_offsets[0])
        } else {
            wrapped
                .diff_row_offsets
                .iter()
                .rev()
                .copied()
                .find(|&row| row < cur)
                .unwrap_or(*wrapped.diff_row_offsets.last().unwrap())
        };
        self.doc_scroll = target;
    }

    fn set_left_scroll_from_track(&mut self, row: u16, track: Rect) {
        if track.height <= 1 || self.layout.last_max_left_scroll == 0 {
            return;
        }
        let rel = row.saturating_sub(track.y).min(track.height - 1) as usize;
        let denom = (track.height - 1) as usize;
        let next = (rel * self.layout.last_max_left_scroll + denom / 2) / denom;
        self.set_current_left_scroll(next);
    }

    fn set_h_scroll_from_track(&mut self, col: u16, track: Rect) {
        if track.width <= 1 || self.layout.last_max_h_scroll == 0 {
            return;
        }
        let rel = col.saturating_sub(track.x).min(track.width - 1) as usize;
        let denom = (track.width - 1) as usize;
        self.doc_h_scroll = (rel * self.layout.last_max_h_scroll + denom / 2) / denom;
    }

    fn set_v_scroll_from_track(&mut self, row: u16, track: Rect) {
        if track.height <= 1 || self.layout.last_max_v_scroll == 0 {
            return;
        }
        let rel = row.saturating_sub(track.y).min(track.height - 1) as usize;
        let denom = (track.height - 1) as usize;
        self.doc_scroll = (rel * self.layout.last_max_v_scroll + denom / 2) / denom;
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        let pos = Position::new(mouse.column, mouse.row);

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag_target = None;

                if self.layout.tab_bar_rect.contains(pos) {
                    if let Some(back_rect) = self.layout.nav_back_btn
                        && back_rect.contains(pos)
                    {
                        self.go_back();
                        return;
                    }
                    if let Some(fwd_rect) = self.layout.nav_forward_btn
                        && fwd_rect.contains(pos)
                    {
                        self.go_forward();
                        return;
                    }
                    for &(rect, tab_idx) in &self.layout.nav_pills {
                        if rect.contains(pos) {
                            if tab_idx == self.active_tab
                                && matches!(self.dataset.tabs[tab_idx].kind, TabKind::Tag(_))
                            {
                                // Clicking the already-active `#tag ▾` pill opens `Tags` to pick another tag.
                                if let TabKind::Tag(cur_name) =
                                    self.dataset.tabs[tab_idx].kind.clone()
                                    && let Some(tpos) =
                                        self.dataset.tags.iter().position(|t| t.name == cur_name)
                                {
                                    self.selected_indices[1] = tpos;
                                }
                                self.switch_tab(1);
                            } else {
                                self.switch_tab(tab_idx);
                            }
                            return;
                        }
                    }
                    return;
                }

                if self.layout.left_pane_rect.contains(pos) {
                    self.focus = FocusPane::Left;

                    if let Some(l_track) = self.layout.left_v_scrollbar
                        && l_track.contains(pos)
                    {
                        self.set_left_scroll_from_track(mouse.row, l_track);
                        self.drag_target = Some(DragTarget::LeftVerticalScrollbar);
                        return;
                    }

                    let inner = self.layout.left_inner_rect;
                    if inner.contains(pos) {
                        let vline = self.current_left_scroll() + (mouse.row - inner.y) as usize;
                        if let Some(card_idx) = self
                            .layout
                            .left_card_ranges
                            .iter()
                            .position(|r| r.contains(&vline))
                        {
                            if matches!(self.dataset.tabs[self.active_tab].kind, TabKind::Tags) {
                                if self.current_list_selected() == card_idx {
                                    self.enter_tag_by_index(card_idx);
                                } else {
                                    self.select_list_item(card_idx, false);
                                }
                            } else {
                                self.select_list_item(card_idx, true);
                            }
                        }
                    }
                    return;
                }

                if self.layout.right_pane_rect.contains(pos) {
                    self.focus = FocusPane::Right;

                    if let Some(prev_btn) = self.layout.h_prev_btn
                        && prev_btn.contains(pos)
                    {
                        self.scroll_h_by(-16);
                        return;
                    }
                    if let Some(next_btn) = self.layout.h_next_btn
                        && next_btn.contains(pos)
                    {
                        self.scroll_h_by(16);
                        return;
                    }
                    if let Some(h_track) = self.layout.right_h_scrollbar
                        && h_track.contains(pos)
                    {
                        self.set_h_scroll_from_track(mouse.column, h_track);
                        self.drag_target = Some(DragTarget::HorizontalScrollbar);
                        return;
                    }
                    if let Some(v_track) = self.layout.right_v_scrollbar
                        && v_track.contains(pos)
                    {
                        self.set_v_scroll_from_track(mouse.row, v_track);
                        self.drag_target = Some(DragTarget::VerticalScrollbar);
                        return;
                    }

                    self.drag_target = Some(DragTarget::RightClick {
                        start_col: mouse.column,
                        start_row: mouse.row,
                        moved: false,
                    });
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => match self.drag_target {
                Some(DragTarget::LeftVerticalScrollbar) => {
                    if let Some(l_track) = self.layout.left_v_scrollbar {
                        self.set_left_scroll_from_track(mouse.row, l_track);
                    }
                }
                Some(DragTarget::HorizontalScrollbar) => {
                    if let Some(h_track) = self.layout.right_h_scrollbar {
                        self.set_h_scroll_from_track(mouse.column, h_track);
                    }
                }
                Some(DragTarget::VerticalScrollbar) => {
                    if let Some(v_track) = self.layout.right_v_scrollbar {
                        self.set_v_scroll_from_track(mouse.row, v_track);
                    }
                }
                Some(DragTarget::RightClick {
                    start_col,
                    start_row,
                    mut moved,
                }) => {
                    if mouse.column.abs_diff(start_col) > 1 || mouse.row != start_row {
                        moved = true;
                    }
                    self.drag_target = Some(DragTarget::RightClick {
                        start_col,
                        start_row,
                        moved,
                    });
                }
                None => {}
            },
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(DragTarget::RightClick { moved: false, .. }) = self.drag_target
                    && let Some(target) = self.link_at_right_cell(mouse.column, mouse.row)
                {
                    self.follow_link(&target);
                }
                self.drag_target = None;
            }
            MouseEventKind::ScrollUp => {
                if self.layout.right_pane_rect.contains(pos)
                    && mouse.modifiers.contains(KeyModifiers::SHIFT)
                {
                    self.scroll_h_by(-8);
                } else if self.layout.left_pane_rect.contains(pos) {
                    self.scroll_left_by(-3);
                } else if self.layout.right_pane_rect.contains(pos) {
                    self.doc_scroll = self.doc_scroll.saturating_sub(3);
                }
            }
            MouseEventKind::ScrollDown => {
                if self.layout.right_pane_rect.contains(pos)
                    && mouse.modifiers.contains(KeyModifiers::SHIFT)
                {
                    self.scroll_h_by(8);
                } else if self.layout.left_pane_rect.contains(pos) {
                    self.scroll_left_by(3);
                } else if self.layout.right_pane_rect.contains(pos) {
                    self.doc_scroll = self.doc_scroll.saturating_add(3);
                }
            }
            // Ignore `ScrollLeft` / `ScrollRight`: trackpads emit stray horizontal wheel ticks
            // during normal vertical two-finger scrolling with no terminal-level axis lock.
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Result<bool> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => return Ok(true),
                KeyCode::Char('o') => {
                    self.go_back();
                    return Ok(false);
                }
                KeyCode::Char('i') => {
                    self.go_forward();
                    return Ok(false);
                }
                KeyCode::Char('d') => {
                    let step = (self.last_right_height / 2).max(1);
                    self.doc_scroll = self.doc_scroll.saturating_add(step);
                    return Ok(false);
                }
                KeyCode::Char('u') => {
                    let step = (self.last_right_height / 2).max(1);
                    self.doc_scroll = self.doc_scroll.saturating_sub(step);
                    return Ok(false);
                }
                _ => {}
            }
        }

        if key.modifiers.contains(KeyModifiers::ALT) {
            match key.code {
                KeyCode::Left => {
                    self.go_back();
                    return Ok(false);
                }
                KeyCode::Right => {
                    self.go_forward();
                    return Ok(false);
                }
                _ => {}
            }
        }

        if key.modifiers.contains(KeyModifiers::SHIFT) {
            match key.code {
                KeyCode::Left => {
                    self.scroll_h_by(-6);
                    return Ok(false);
                }
                KeyCode::Right => {
                    self.scroll_h_by(6);
                    return Ok(false);
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(true),
            KeyCode::Char('[') | KeyCode::Backspace => self.go_back(),
            KeyCode::Char(']') => self.go_forward(),
            KeyCode::Tab => self.cycle_visible_nav(true),
            KeyCode::BackTab => self.cycle_visible_nav(false),
            KeyCode::Char('H') | KeyCode::Char('<') => self.scroll_h_by(-6),
            KeyCode::Char('L') | KeyCode::Char('>') => self.scroll_h_by(6),
            KeyCode::Char('0') => self.doc_h_scroll = 0,
            KeyCode::Left => {
                if self.focus == FocusPane::Right && self.doc_h_scroll > 0 {
                    self.scroll_h_by(-8);
                } else {
                    self.focus = FocusPane::Left;
                }
            }
            KeyCode::Right => {
                if self.focus == FocusPane::Left {
                    self.focus = FocusPane::Right;
                } else {
                    self.scroll_h_by(8);
                }
            }
            KeyCode::Char('h') => {
                self.focus = FocusPane::Left;
            }
            KeyCode::Char('l') => {
                self.focus = FocusPane::Right;
            }
            KeyCode::Enter => {
                if self.focus == FocusPane::Left {
                    if matches!(self.dataset.tabs[self.active_tab].kind, TabKind::Tags) {
                        let tag_idx = self.current_list_selected();
                        self.enter_tag_by_index(tag_idx);
                    } else {
                        self.focus = FocusPane::Right;
                    }
                }
            }
            KeyCode::Down | KeyCode::Char('j') => match self.focus {
                FocusPane::Left => self.move_list_by(1, true),
                FocusPane::Right => self.doc_scroll = self.doc_scroll.saturating_add(1),
            },
            KeyCode::Up | KeyCode::Char('k') => match self.focus {
                FocusPane::Left => self.move_list_by(-1, true),
                FocusPane::Right => self.doc_scroll = self.doc_scroll.saturating_sub(1),
            },
            KeyCode::PageDown => {
                let step = self.last_right_height.saturating_sub(2).max(1);
                match self.focus {
                    FocusPane::Left => self.move_list_by(6, true),
                    FocusPane::Right => self.doc_scroll = self.doc_scroll.saturating_add(step),
                }
            }
            KeyCode::PageUp => {
                let step = self.last_right_height.saturating_sub(2).max(1);
                match self.focus {
                    FocusPane::Left => self.move_list_by(-6, true),
                    FocusPane::Right => self.doc_scroll = self.doc_scroll.saturating_sub(step),
                }
            }
            KeyCode::Home | KeyCode::Char('g') => match self.focus {
                FocusPane::Left => self.select_list_item(0, true),
                FocusPane::Right => self.doc_scroll = 0,
            },
            KeyCode::End | KeyCode::Char('G') => match self.focus {
                FocusPane::Left => {
                    let len = self.current_list_len();
                    if len > 0 {
                        self.select_list_item(len - 1, true);
                    }
                }
                FocusPane::Right => {
                    self.doc_scroll = usize::MAX / 2;
                }
            },
            KeyCode::Char('n') => self.jump_diff(true),
            KeyCode::Char('N') => self.jump_diff(false),
            KeyCode::Char('r') => {
                let _ = self.reload();
            }
            _ => {}
        }

        Ok(false)
    }
}

fn first_error_line(err: &anyhow::Error) -> String {
    err.to_string()
        .lines()
        .next()
        .unwrap_or("invalid configuration or markdown")
        .to_string()
}

struct MouseCaptureGuard;

impl Drop for MouseCaptureGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableMouseCapture);
    }
}

pub fn run_tui(
    loaded: LoadedConfig,
    explicit_config: Option<PathBuf>,
    cwd: PathBuf,
    base_rev: String,
) -> Result<()> {
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        bail!("'mdoracle tui' requires an interactive terminal (TTY)");
    }

    let mut watcher = watch::WorkspaceWatcher::start(&loaded);
    let mut app = App::new(loaded, explicit_config, cwd, base_rev)?;
    let mut terminal = ratatui::init();
    execute!(io::stdout(), EnableMouseCapture)?;
    let _mouse_guard = MouseCaptureGuard;

    let loop_res = (|| -> Result<()> {
        let mut needs_draw = true;

        loop {
            if let Some(w) = watcher.as_mut()
                && w.poll_should_reload(Instant::now())
            {
                if let Some(new_loaded) = app.reload() {
                    watcher = watch::WorkspaceWatcher::start(&new_loaded);
                }
                needs_draw = true;
            }

            if needs_draw {
                terminal.draw(|frame| {
                    app.last_right_height = frame.area().height.saturating_sub(5) as usize;
                    ui::draw(frame, &mut app);
                })?;
                needs_draw = false;
            }

            let timeout = watcher
                .as_ref()
                .map(|w| w.next_poll_timeout(Instant::now()))
                .unwrap_or(watch::IDLE_POLL_INTERVAL);

            if event::poll(timeout)? {
                loop {
                    match event::read()? {
                        Event::Key(key) if key.kind == KeyEventKind::Press => {
                            if app.handle_key(key)? {
                                return Ok(());
                            }
                            needs_draw = true;
                        }
                        Event::Mouse(mouse) => {
                            app.handle_mouse(mouse);
                            needs_draw = true;
                        }
                        Event::Resize(_, _) => {
                            needs_draw = true;
                        }
                        _ => {}
                    }
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
        }
    })();

    drop(_mouse_guard);
    ratatui::restore();
    loop_res
}
