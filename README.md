# mdoracle

Tag-indexed catalog, link validator, and TUI viewer for Markdown documentation.

`mdoracle` keeps large agent-facing documentation sets discoverable without bloating initial prompt context or duplicating summaries across hand-maintained index files. Each governed Markdown file carries only `description` and `tags` in YAML frontmatter. Agents query tags and CWD-relative document lists via the CLI, CI validates links and anchors with [`markdown-rs`](https://github.com/wooorm/markdown-rs), and humans review documentation and uncommitted diffs in a two-pane terminal UI.

## Install

```sh
cargo install --path .
```

## Configuration

Place `mdoracle.yaml` at the repository root:

```yaml
include:
  - docs/**/*.md

exclude: []

check:
  - AGENTS.md
  - README.md

tags:
  auth: Session tokens, API keys, and permission checks.
  http: Request routing, middleware, and response serialization.
  http/timeouts: Upstream connection, read, and idle timeout policies.
  storage: Database schema migrations, queries, and retention jobs.
```

- `include` / `exclude`: Glob patterns for governed documentation files (require YAML frontmatter and link checking).
- `check`: Optional glob patterns for plain Markdown files (such as `AGENTS.md` or `README.md`) whose relative links and anchors are also validated without requiring `mdoracle` frontmatter.
- `tags`: Closed map of lowercase tag identifiers (`[a-z0-9-]+`, with optional single-slash `parent/child` sub-tags whose `parent` is also a defined top-level tag) to their scope descriptions.

## Document Frontmatter

Every governed Markdown file matched by `include` begins with two YAML fields:

```yaml
---
description: Enforces bounded connection and read deadlines on outbound upstream HTTP requests.
tags: [http/timeouts]
---
```

Unknown frontmatter keys, empty descriptions, empty tag lists, redundant `[parent, parent/child]` pairs, and undeclared tags are rejected.

## Commands

- `mdoracle` (or `mdoracle -h` / `mdoracle --help`) — Print command help.
- `mdoracle tags [--count]` — List all defined tags and their descriptions (with optional document counts).
- `mdoracle list [TAG[,TAG...]]` — List CWD-relative `PATH` and `description` for documents matching any of the comma-separated tags (`parent` matches both `parent` and `parent/*`; `parent/child` matches only `parent/child`; omit to list all governed documents).
- `mdoracle check` — Validate frontmatter schemas, tag vocabulary, relative file links, Markdown `#heading` anchors, and source `#Lstart-Lend` line bounds.
- `mdoracle tui [--base <REV>]` — Open the interactive two-pane TUI viewer:
  - Views for `All` (sorted by modification time), `Tags` (`tag` + `description` with `mdoracle.yaml` preview), and every individual tag.
  - Full-document raw Markdown syntax highlighting (`syntect` + `two-face`) with uncommitted deleted (`-`) and added (`+`) diff lines interleaved directly in place against `HEAD` (or `--base <REV>`), plus live debounced auto-reload on file and Git ref changes.

## License

MIT
