use std::fs;
use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn setup_sample_workspace() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(
        root,
        "mdoracle.yaml",
        r#"include:
  - docs/**/*.md

check:
  - AGENTS.md

tags:
  auth: Session tokens, API keys, and permission checks.
  http: Request routing, retries, and timeout policies.
  storage: Database migrations, connection pooling, and backups.
"#,
    );

    write_file(
        root,
        "AGENTS.md",
        r#"# AGENTS

Run `mdoracle tags` and `mdoracle list <tag1,tag2>`. See [Tokens](docs/auth/tokens.md#revocation).
"#,
    );

    write_file(
        root,
        "src/router.rs",
        "pub fn route() -> bool {\n    true\n}\n",
    );

    write_file(
        root,
        "docs/auth/tokens.md",
        r#"---
description: Issues short-lived session tokens and validates revocation lists on authenticated endpoints.
tags: [auth, http]
---

# Tokens

## Revocation

See [Retries](retries.md).
"#,
    );

    write_file(
        root,
        "docs/auth/retries.md",
        r#"---
description: Applies exponential backoff and idempotency checks to outbound HTTP retries.
tags: [http, storage]
---

# Retries

Implemented near [router.rs](../../src/router.rs#L1-L3).
"#,
    );

    write_file(
        root,
        "docs/storage/migrations.md",
        r#"---
description: Runs forward-only SQL schema migrations inside advisory lock transactions.
tags: [storage]
---

# Migrations

Details for database migration ordering.
"#,
    );

    dir
}

#[test]
fn bare_command_prints_help_without_requiring_config() {
    let empty = TempDir::new().unwrap();
    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(empty.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage: mdoracle"))
        .stdout(predicate::str::contains("tags"))
        .stdout(predicate::str::contains("list"))
        .stdout(predicate::str::contains("check"));
}

#[test]
fn tags_prints_defined_tags_and_optional_counts() {
    let dir = setup_sample_workspace();

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(dir.path())
        .arg("tags")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "auth     Session tokens, API keys, and permission checks.",
        ))
        .stdout(predicate::str::contains(
            "http     Request routing, retries, and timeout policies.",
        ))
        .stdout(predicate::str::contains(
            "storage  Database migrations, connection pooling, and backups.",
        ));

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(dir.path())
        .args(["tags", "--count"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "auth     1  Session tokens, API keys, and permission checks.",
        ))
        .stdout(predicate::str::contains(
            "http     2  Request routing, retries, and timeout policies.",
        ))
        .stdout(predicate::str::contains(
            "storage  2  Database migrations, connection pooling, and backups.",
        ));
}

#[test]
fn list_supports_comma_union_and_cwd_relative_paths() {
    let dir = setup_sample_workspace();

    // Comma-separated tags return the deduplicated union.
    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(dir.path())
        .args(["list", "auth,storage"])
        .assert()
        .success()
        .stdout(predicate::str::contains("docs/storage/migrations.md"))
        .stdout(predicate::str::contains("docs/auth/tokens.md"))
        .stdout(predicate::str::contains("docs/auth/retries.md"));

    // Running from a subdirectory prints paths relative to CWD.
    let sub = dir.path().join("src");
    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(&sub)
        .args(["list", "auth"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "../docs/auth/tokens.md  Issues short-lived session tokens and validates revocation lists on authenticated endpoints.",
        ));

    // Unknown tag fails loudly.
    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(dir.path())
        .args(["list", "nonexistent"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown tag 'nonexistent'"));
}

#[test]
fn check_passes_on_valid_workspace_and_catches_errors() {
    let dir = setup_sample_workspace();

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(dir.path())
        .arg("check")
        .assert()
        .success()
        .stdout(predicate::str::contains("ok: 3 documents, 3 links checked"));

    // Introduce unknown tag, broken anchor, and out-of-bounds line range.
    write_file(
        dir.path(),
        "docs/bad.md",
        r#"---
description: Broken test doc.
tags: [unknown-tag]
---

# Bad

See [missing anchor](auth/tokens.md#no-such-heading) and [bad line](../src/router.rs#L1-L99).
"#,
    );

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(dir.path())
        .arg("check")
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown tag 'unknown-tag'"))
        .stderr(predicate::str::contains(
            "missing heading anchor '#no-such-heading'",
        ))
        .stderr(predicate::str::contains(
            "line anchor '#L1-L99' out of range",
        ));
}

#[test]
fn subtags_require_defined_parent_cap_depth_and_rollup_cleanly() {
    // 1. Sub-tag without a defined top-level parent tag is rejected.
    let orphan = TempDir::new().unwrap();
    write_file(
        orphan.path(),
        "mdoracle.yaml",
        r#"include:
  - docs/**/*.md
tags:
  http/timeouts: Sub-tag without top-level parent.
"#,
    );
    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(orphan.path())
        .arg("tags")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "sub-tag 'http/timeouts' requires top-level tag 'http'",
        ));

    // 2. Depth >= 3 (more than one '/') is rejected.
    let deep = TempDir::new().unwrap();
    write_file(
        deep.path(),
        "mdoracle.yaml",
        r#"include:
  - docs/**/*.md
tags:
  http: HTTP service rules.
  http/timeouts: Timeout policies.
  http/timeouts/read: Too deep.
"#,
    );
    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(deep.path())
        .arg("tags")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "invalid tag name 'http/timeouts/read'",
        ));

    // 3. Valid two-level sub-tag rolls up into parent for `tags --count` and `list <parent>`,
    // filters narrowly for `list <parent/child>`, and rejects redundant `[parent, parent/child]`.
    let ws = TempDir::new().unwrap();
    write_file(
        ws.path(),
        "mdoracle.yaml",
        r#"include:
  - docs/**/*.md
tags:
  http: HTTP routing and middleware.
  http/timeouts: Connection and read timeouts.
"#,
    );
    write_file(
        ws.path(),
        "docs/routing.md",
        "---\ndescription: Request path matching rules.\ntags: [http]\n---\n\n# Routing\n",
    );
    write_file(
        ws.path(),
        "docs/timeouts.md",
        "---\ndescription: Upstream read deadline configuration.\ntags: [http/timeouts]\n---\n\n# Timeouts\n",
    );

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(ws.path())
        .arg("check")
        .assert()
        .success();

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(ws.path())
        .args(["tags", "--count"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "http           2  HTTP routing and middleware.",
        ))
        .stdout(predicate::str::contains(
            "http/timeouts  1  Connection and read timeouts.",
        ));

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(ws.path())
        .args(["list", "http/timeouts"])
        .assert()
        .success()
        .stdout(predicate::str::contains("docs/timeouts.md"))
        .stdout(predicate::str::contains("docs/routing.md").not());

    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(ws.path())
        .args(["list", "http"])
        .assert()
        .success()
        .stdout(predicate::str::contains("docs/routing.md"))
        .stdout(predicate::str::contains("docs/timeouts.md"));

    // Redundant `[http, http/timeouts]` in frontmatter fails `mdoracle check`.
    write_file(
        ws.path(),
        "docs/timeouts.md",
        "---\ndescription: Upstream read deadline configuration.\ntags: [http, http/timeouts]\n---\n\n# Timeouts\n",
    );
    Command::cargo_bin("mdoracle")
        .unwrap()
        .current_dir(ws.path())
        .arg("check")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "redundant parent tag 'http' alongside sub-tag 'http/timeouts'",
        ));
}

#[test]
fn tui_renders_tabs_and_inline_uncommitted_diffs_against_head() {
    let dir = setup_sample_workspace();
    let root = fs::canonicalize(dir.path()).unwrap();

    // Initialize a real Git repository and commit the initial workspace as HEAD.
    let repo = git2::Repository::init(&root).unwrap();
    {
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("Tester", "tester@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();
    }

    // Make uncommitted changes: modify tokens.md, add backups.md, delete migrations.md.
    write_file(
        &root,
        "docs/auth/tokens.md",
        r#"---
description: Issues short-lived session tokens and validates revocation lists on authenticated endpoints.
tags: [auth, http]
---

# Tokens

## Revocation

Updated uncommitted sentence for diff view.
"#,
    );
    write_file(
        &root,
        "docs/storage/backups.md",
        r#"---
description: Nightly encrypted snapshot retention schedule.
tags: [storage]
---

# Backups
"#,
    );
    fs::remove_file(root.join("docs/storage/migrations.md")).unwrap();

    let loaded = mdoracle::config::LoadedConfig::load(None, &root).unwrap();
    let mut app = mdoracle::tui::App::new(loaded, None, root.clone(), "HEAD".to_string()).unwrap();

    assert_eq!(app.dataset.total_changed_docs, 3);
    // Tabs: All, Tags, auth, http, storage (5 total).
    assert_eq!(app.dataset.tabs.len(), 5);

    let backend = ratatui::backend::TestBackend::new(120, 32);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();

    for tab_idx in 0..app.dataset.tabs.len() {
        app.active_tab = tab_idx;
        terminal
            .draw(|frame| mdoracle::tui::ui::draw(frame, &mut app))
            .unwrap();
    }

    // Verify inline diff lines on the modified document.
    let tok_idx = app
        .dataset
        .docs
        .iter()
        .position(|d| d.rel_path == "docs/auth/tokens.md")
        .unwrap();
    let tok = &app.dataset.docs[tok_idx];
    assert_eq!(tok.status, mdoracle::tui::data::ChangeKind::Modified);

    let hl = mdoracle::tui::highlight::Highlighter::new();
    let prepared = hl.prepare("md", &tok.old_source, &tok.new_source, None);
    assert!(prepared.has_diff);
    assert!(
        prepared
            .logical_lines
            .iter()
            .any(|l| l.tag == similar::ChangeTag::Delete)
    );
    assert!(
        prepared
            .logical_lines
            .iter()
            .any(|l| l.tag == similar::ChangeTag::Insert)
    );
}

#[test]
fn tui_wraps_prose_handles_tables_links_and_back_forward_navigation() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let dir = setup_sample_workspace();
    let root = fs::canonicalize(dir.path()).unwrap();

    write_file(
        &root,
        "docs/auth/tokens.md",
        r#"---
description: Issues short-lived session tokens and validates revocation lists on authenticated endpoints.
tags: [auth, http]
---

# Tokens

  - A long bullet item whose continuation line should wrap at word boundaries with hanging indentation instead of chopping words in half.

Jump to [Retries](retries.md#retries).

| Column A | Column B | Column C | Column D | Column E | Column F | Column G | Column H |
| --- | --- | --- | --- | --- | --- | --- | --- |
| alpha | beta | gamma | delta | epsilon | zeta | eta | theta |
"#,
    );

    let hl = mdoracle::tui::highlight::Highlighter::new();
    let src = fs::read_to_string(root.join("docs/auth/tokens.md")).unwrap();
    let prepared = hl.prepare("md", &src, &src, None);

    let bullet = prepared
        .logical_lines
        .iter()
        .find(|l| l.segments.iter().any(|s| s.text.contains("long bullet")))
        .unwrap();
    assert!(!bullet.nowrap);

    let table_header = prepared
        .logical_lines
        .iter()
        .find(|l| l.segments.iter().any(|s| s.text.contains("Column A")))
        .unwrap();
    assert!(table_header.nowrap);

    let wrapped = prepared.wrap_to_width(52, 0);
    assert!(wrapped.max_h_scroll > 0);
    let joined_rows: Vec<String> = wrapped
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|sp| sp.content.as_ref())
                .collect::<String>()
        })
        .collect();
    assert!(
        joined_rows.iter().any(|r| r.contains("boundaries")),
        "expected 'boundaries' not to be chopped in half: {joined_rows:#?}"
    );
    assert!(
        joined_rows.iter().any(|r| r.ends_with('▸')),
        "expected wide table row to show right overflow indicator '▸': {joined_rows:#?}"
    );

    // Verify Top Nav, two-click tag entry, inline link click, and Back/Forward buttons.
    let loaded = mdoracle::config::LoadedConfig::load(None, &root).unwrap();
    let mut app = mdoracle::tui::App::new(loaded, None, root, "HEAD".to_string()).unwrap();
    let backend = ratatui::backend::TestBackend::new(100, 28);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| mdoracle::tui::ui::draw(frame, &mut app))
        .unwrap();

    // 1. Click "Tags" pill in Top Nav.
    let (tags_rect, tags_idx) = app.layout.nav_pills[1];
    assert_eq!(tags_idx, 1);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tags_rect.x + 1,
        row: tags_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.active_tab, 1);
    assert!(app.can_go_back());
    terminal
        .draw(|frame| mdoracle::tui::ui::draw(frame, &mut app))
        .unwrap();

    // 2. Click an unselected tag ("http", index 1) once -> selects it without leaving `Tags`;
    //    clicking it a second time while selected enters `#http` (`tab_idx == 3`).
    let second_tag_row =
        app.layout.left_inner_rect.y + (app.layout.left_card_ranges[1].start as u16);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.layout.left_inner_rect.x + 2,
        row: second_tag_row,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.active_tab, 1);
    assert_eq!(app.current_list_selected(), 1);

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.layout.left_inner_rect.x + 2,
        row: second_tag_row,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.active_tab, 3);
    assert_eq!(app.pinned_tag_tab, Some(3));
    terminal
        .draw(|frame| mdoracle::tui::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.active_document_header().0, "docs/auth/retries.md");

    // Navigate to `docs/auth/tokens.md` (index 1 in `#http`) to test table scroll and link jump.
    let second_doc_row =
        app.layout.left_inner_rect.y + (app.layout.left_card_ranges[1].start as u16);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.layout.left_inner_rect.x + 2,
        row: second_doc_row,
        modifiers: KeyModifiers::NONE,
    });
    terminal
        .draw(|frame| mdoracle::tui::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.active_document_header().0, "docs/auth/tokens.md");

    // Verify `←` and `→` sit on the right half of the Top Nav bar.
    let back_btn = app.layout.nav_back_btn.unwrap();
    let fwd_btn = app.layout.nav_forward_btn.unwrap();
    assert!(back_btn.x > 80);
    assert!(fwd_btn.x > back_btn.x);

    // 3. Stray trackpad `ScrollRight` is ignored; explicit `Shift + ScrollDown` scrolls horizontally.
    let right = app.layout.right_pane_rect;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollRight,
        column: right.x + 5,
        row: right.y + 5,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.doc_h_scroll, 0);

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: right.x + 5,
        row: right.y + 5,
        modifiers: KeyModifiers::SHIFT,
    });
    assert!(app.doc_h_scroll > 0);
    app.doc_h_scroll = 0;
    terminal
        .draw(|frame| mdoracle::tui::ui::draw(frame, &mut app))
        .unwrap();

    // 4. Click the inline Markdown link `[Retries](retries.md#retries)` in the Right pane.
    let wrapped_cur = app.ensure_wrapped_current(app.layout.right_inner_rect.width as usize);
    let (link_vrow, link_x) = wrapped_cur
        .row_links
        .iter()
        .enumerate()
        .find_map(|(r, links)| links.first().map(|(x_range, _)| (r, x_range.start)))
        .expect("expected clickable inline link in tokens.md");

    let click_col = app.layout.right_inner_rect.x + link_x;
    let click_row = app.layout.right_inner_rect.y + (link_vrow as u16);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: click_col,
        row: click_row,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: click_col,
        row: click_row,
        modifiers: KeyModifiers::NONE,
    });
    terminal
        .draw(|frame| mdoracle::tui::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.active_document_header().0, "docs/auth/retries.md");

    // 5. Click `←` Back in Top Nav -> returns to `tokens.md`, then `→` Forward returns to `retries.md`.
    let back_btn = app.layout.nav_back_btn.unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: back_btn.x + 1,
        row: back_btn.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.active_document_header().0, "docs/auth/tokens.md");
    assert!(app.can_go_forward());

    let fwd_btn = app.layout.nav_forward_btn.unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: fwd_btn.x + 1,
        row: fwd_btn.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.active_document_header().0, "docs/auth/retries.md");
}

#[test]
fn tui_watcher_detects_file_and_git_commits_and_preserves_view_on_reload() {
    use std::thread;
    use std::time::{Duration, Instant};

    let dir = setup_sample_workspace();
    let root = fs::canonicalize(dir.path()).unwrap();

    let repo = git2::Repository::init(&root).unwrap();
    let sig = git2::Signature::now("Tester", "tester@example.com").unwrap();
    {
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
            .unwrap();
    }

    let loaded = mdoracle::config::LoadedConfig::load(None, &root).unwrap();
    let mut watcher = mdoracle::tui::watch::WorkspaceWatcher::start(&loaded).unwrap();
    let mut app = mdoracle::tui::App::new(loaded, None, root.clone(), "HEAD".to_string()).unwrap();

    // Navigate so `back_stack` and `doc_scroll` have state that must survive reloads.
    app.follow_link(&mdoracle::tui::highlight::LinkTarget {
        rel_path: "docs/auth/retries.md".to_string(),
        fragment: None,
    });
    app.doc_scroll = 3;
    assert!(app.can_go_back());
    assert_eq!(app.dataset.total_changed_docs, 0);

    // 1. Modify a governed Markdown file on disk and wait for watcher debounce to trigger.
    write_file(
        &root,
        "docs/auth/retries.md",
        r#"---
description: Applies exponential backoff and idempotency checks to outbound HTTP retries.
tags: [http, storage]
---

# Retries

Updated live paragraph while TUI is open.
"#,
    );

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut reloaded_file = false;
    while Instant::now() < deadline {
        if watcher.poll_should_reload(Instant::now()) {
            app.reload();
            reloaded_file = true;
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }
    assert!(reloaded_file, "watcher did not fire after Markdown edit");
    assert_eq!(app.dataset.total_changed_docs, 1);
    assert_eq!(app.doc_scroll, 3);
    assert!(app.can_go_back());

    // 2. Commit the change in Git (no working-tree file edit!) -> watcher detects `refs/heads/*`
    // and clears uncommitted diff state back to 0.
    {
        let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(
            Some("HEAD"),
            &sig,
            &sig,
            "Commit doc edit",
            &tree,
            &[&head_commit],
        )
        .unwrap();
    }

    let git_deadline = Instant::now() + Duration::from_secs(4);
    let mut reloaded_git = false;
    while Instant::now() < git_deadline {
        if watcher.poll_should_reload(Instant::now()) {
            app.reload();
            if app.dataset.total_changed_docs == 0 {
                reloaded_git = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    assert!(reloaded_git, "watcher did not fire after git commit");
    assert_eq!(app.dataset.total_changed_docs, 0);
    assert_eq!(app.doc_scroll, 3);
    assert!(app.can_go_back());

    // 3. Transient broken `mdoracle.yaml` pauses reload gracefully without dropping current state.
    let valid_cfg = fs::read_to_string(root.join("mdoracle.yaml")).unwrap();
    write_file(&root, "mdoracle.yaml", "include: [\n");
    app.reload();
    assert!(app.reload_error.is_some());
    assert_eq!(app.dataset.docs.len(), 3);

    write_file(&root, "mdoracle.yaml", &valid_cfg);
    app.reload();
    assert!(app.reload_error.is_none());
}
