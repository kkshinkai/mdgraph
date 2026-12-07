use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use globset::{Glob, GlobSet, GlobSetBuilder};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::config::{LoadedConfig, normalize_rel_string, to_repo_rel};

const IGNORED_WORKTREE_DIRS: &[&str] = &[".git", "node_modules", "target", "dist"];
const GIT_HEAD_FILES: &[&str] = &[
    "HEAD",
    "packed-refs",
    "ORIG_HEAD",
    "MERGE_HEAD",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
];

pub const DEBOUNCE_QUIET: Duration = Duration::from_millis(160);
pub const MAX_BATCH_WAIT: Duration = Duration::from_millis(800);
pub const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(120);

pub struct WorkspaceWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<()>,
    first_dirty_at: Option<Instant>,
    last_dirty_at: Option<Instant>,
}

struct EventFilter {
    root_dir: PathBuf,
    config_path: PathBuf,
    include_set: GlobSet,
    exclude_set: GlobSet,
    git_dirs: Vec<PathBuf>,
    git_refs_dirs: Vec<PathBuf>,
}

impl WorkspaceWatcher {
    pub fn start(loaded: &LoadedConfig) -> Option<Self> {
        let filter = EventFilter::build(loaded)?;
        let (tx, rx) = mpsc::channel::<()>();

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res
                && filter.is_relevant(&event)
            {
                let _ = tx.send(());
            }
        })
        .ok()?;

        register_watches(&mut watcher, loaded);

        Some(Self {
            _watcher: watcher,
            rx,
            first_dirty_at: None,
            last_dirty_at: None,
        })
    }

    /// Drains pending watcher signals and returns `true` once the quiet debounce window
    /// (or maximum batch cap) has elapsed.
    pub fn poll_should_reload(&mut self, now: Instant) -> bool {
        let mut received = false;
        while self.rx.try_recv().is_ok() {
            received = true;
        }
        if received {
            if self.first_dirty_at.is_none() {
                self.first_dirty_at = Some(now);
            }
            self.last_dirty_at = Some(now);
        }

        let (Some(first), Some(last)) = (self.first_dirty_at, self.last_dirty_at) else {
            return false;
        };

        if now.saturating_duration_since(last) >= DEBOUNCE_QUIET
            || now.saturating_duration_since(first) >= MAX_BATCH_WAIT
        {
            self.first_dirty_at = None;
            self.last_dirty_at = None;
            return true;
        }

        false
    }

    /// Computes the next `crossterm::event::poll` timeout so idle sessions sleep calmly
    /// while pending file edits fire right at their debounce deadline.
    pub fn next_poll_timeout(&self, now: Instant) -> Duration {
        let (Some(first), Some(last)) = (self.first_dirty_at, self.last_dirty_at) else {
            return IDLE_POLL_INTERVAL;
        };
        let quiet_rem = DEBOUNCE_QUIET.saturating_sub(now.saturating_duration_since(last));
        let cap_rem = MAX_BATCH_WAIT.saturating_sub(now.saturating_duration_since(first));
        quiet_rem.min(cap_rem).max(Duration::from_millis(10))
    }
}

impl EventFilter {
    fn build(loaded: &LoadedConfig) -> Option<Self> {
        let include_set = compile_globs(&loaded.config.include)?;
        let exclude_set = compile_globs(&loaded.config.exclude)?;
        let root_dir =
            fs::canonicalize(&loaded.root_dir).unwrap_or_else(|_| loaded.root_dir.clone());
        let config_path =
            fs::canonicalize(&loaded.config_path).unwrap_or_else(|_| loaded.config_path.clone());

        let mut git_dirs = Vec::new();
        let mut git_refs_dirs = Vec::new();
        if let Ok(repo) = git2::Repository::discover(&root_dir) {
            let git_dir =
                fs::canonicalize(repo.path()).unwrap_or_else(|_| repo.path().to_path_buf());
            let common_dir = fs::canonicalize(repo.commondir())
                .unwrap_or_else(|_| repo.commondir().to_path_buf());

            git_refs_dirs.push(git_dir.join("refs"));
            if common_dir != git_dir {
                git_refs_dirs.push(common_dir.join("refs"));
                git_dirs.push(common_dir);
            }
            git_dirs.push(git_dir);
        }

        Some(Self {
            root_dir,
            config_path,
            include_set,
            exclude_set,
            git_dirs,
            git_refs_dirs,
        })
    }

    fn is_relevant(&self, event: &Event) -> bool {
        if matches!(event.kind, EventKind::Access(_)) {
            return false;
        }
        event.paths.iter().any(|p| self.is_relevant_path(p))
    }

    fn is_relevant_path(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(OsStr::to_str) else {
            return false;
        };
        if is_temp_or_lock_name(file_name) {
            return false;
        }

        if paths_match(path, &self.config_path) {
            return true;
        }

        // Git refs (`refs/heads/...`, `refs/tags/...`) and HEAD / packed-refs changes.
        if self.git_refs_dirs.iter().any(|refs| path.starts_with(refs)) {
            return true;
        }
        if self
            .git_dirs
            .iter()
            .any(|gd| path.parent().is_some_and(|p| p == gd) && GIT_HEAD_FILES.contains(&file_name))
        {
            return true;
        }

        // Ignore `.git`, `node_modules`, `target`, `dist` inside the working tree.
        if let Ok(stripped) = path.strip_prefix(&self.root_dir)
            && stripped.components().any(|c| {
                matches!(c, Component::Normal(seg) if IGNORED_WORKTREE_DIRS.contains(&seg.to_string_lossy().as_ref()))
            })
        {
            return false;
        }

        if let Some(rel) = to_repo_rel(path, &self.root_dir) {
            if self.exclude_set.is_match(&rel) {
                return false;
            }
            if self.include_set.is_match(&rel) {
                return true;
            }
            // Directory rename/removal inside governed tree (e.g. moving a whole docs subfolder).
            if event_ext(path).is_none() && !path.is_file() {
                return self
                    .include_set
                    .is_match(format!("{rel}/__probe__.md").as_str());
            }
        }

        false
    }
}

fn register_watches(watcher: &mut RecommendedWatcher, loaded: &LoadedConfig) {
    let root_dir = fs::canonicalize(&loaded.root_dir).unwrap_or_else(|_| loaded.root_dir.clone());
    let config_path =
        fs::canonicalize(&loaded.config_path).unwrap_or_else(|_| loaded.config_path.clone());

    if let Some(cfg_parent) = config_path.parent() {
        let _ = watcher.watch(cfg_parent, RecursiveMode::NonRecursive);
    }

    // Watch static directory prefixes of `include` globs so we never attach recursive
    // OS watches to `node_modules/` or `target/`.
    let mut prefixes = Vec::new();
    let mut has_root_wildcard = false;
    for pat in &loaded.config.include {
        match static_dir_prefix(pat) {
            Some(prefix) => prefixes.push(prefix),
            None => has_root_wildcard = true,
        }
    }

    let _ = watcher.watch(&root_dir, RecursiveMode::NonRecursive);

    if has_root_wildcard {
        if let Ok(entries) = fs::read_dir(&root_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !IGNORED_WORKTREE_DIRS.contains(&name.as_str()) {
                        let _ = watcher.watch(&path, RecursiveMode::Recursive);
                    }
                }
            }
        }
    } else {
        let mut watched = HashSet::new();
        for prefix in prefixes {
            let dir = root_dir.join(&prefix);
            if dir.is_dir() && watched.insert(dir.clone()) {
                let _ = watcher.watch(&dir, RecursiveMode::Recursive);
            }
        }
    }

    // Watch Git `HEAD` / `packed-refs` and `refs/` across both standard repos and linked worktrees.
    if let Ok(repo) = git2::Repository::discover(&root_dir) {
        let git_dir = fs::canonicalize(repo.path()).unwrap_or_else(|_| repo.path().to_path_buf());
        let common_dir =
            fs::canonicalize(repo.commondir()).unwrap_or_else(|_| repo.commondir().to_path_buf());

        let _ = watcher.watch(&git_dir, RecursiveMode::NonRecursive);
        let git_refs = git_dir.join("refs");
        if git_refs.is_dir() {
            let _ = watcher.watch(&git_refs, RecursiveMode::Recursive);
        }

        if common_dir != git_dir {
            let _ = watcher.watch(&common_dir, RecursiveMode::NonRecursive);
            let common_refs = common_dir.join("refs");
            if common_refs.is_dir() {
                let _ = watcher.watch(&common_refs, RecursiveMode::Recursive);
            }
        }
    }
}

fn static_dir_prefix(pattern: &str) -> Option<String> {
    let norm = normalize_rel_string(pattern);
    let mut parts = Vec::new();
    for seg in norm.split('/') {
        if seg.is_empty()
            || seg.contains('*')
            || seg.contains('?')
            || seg.contains('[')
            || seg.contains('{')
            || seg.ends_with(".md")
        {
            break;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn is_temp_or_lock_name(name: &str) -> bool {
    name.ends_with(".lock")
        || name.ends_with(".swp")
        || name.ends_with(".swo")
        || name.ends_with(".tmp")
        || name.ends_with('~')
        || name.starts_with(".#")
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if a.file_name() != b.file_name() {
        return false;
    }
    fs::canonicalize(a).ok().as_deref() == Some(b)
}

fn event_ext(path: &Path) -> Option<&str> {
    path.extension().and_then(OsStr::to_str)
}

fn compile_globs(patterns: &[String]) -> Option<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        builder.add(Glob::new(&normalize_rel_string(p)).ok()?);
    }
    builder.build().ok()
}
