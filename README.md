# mdoracle

`mdoracle` indexes Markdown files by YAML frontmatter tags, checks relative links and heading or line anchors, and includes a terminal viewer for reading documents alongside uncommitted Git changes.

## Installation

```sh
cargo install --locked mdoracle
```

To build from a local checkout:

```sh
cargo install --path .
```

## Configuration

Create `mdoracle.yaml` at the project root:

```yaml
include:
  - docs/**/*.md

exclude: []

check:
  - README.md

tags:
  auth: Session tokens, API keys, and permission checks.
  http: Request routing, middleware, and response serialization.
  http/timeouts: Upstream connection, read, and idle timeout policies.
  storage: Database schema migrations, queries, and retention jobs.
```

- `include` / `exclude`: Glob patterns selecting indexed Markdown files. Matched files require YAML frontmatter and have their links checked.
- `check`: Optional glob patterns for plain Markdown files whose relative links and anchors are checked without requiring frontmatter.
- `tags`: Allowed tag names (`[a-z0-9-]+`, or `parent/child` when `parent` is also defined) mapped to their descriptions.

## Frontmatter

Each file matched by `include` begins with two YAML fields:

```yaml
---
description: Enforces connection and read deadlines on outbound HTTP requests.
tags: [http/timeouts]
---
```

Unknown frontmatter fields, empty descriptions, empty tag lists, undeclared tags, and redundant `[parent, parent/child]` pairs are reported as errors by `mdoracle check`.

## Usage

- `mdoracle` (or `mdoracle --help`): Print command help.
- `mdoracle tags [--count]`: List defined tags and descriptions, optionally with matching document counts.
- `mdoracle list [TAG[,TAG...]]`: Print path (relative to the current directory) and description for matching documents. Querying `parent` matches `parent` and `parent/*`; querying `parent/child` matches only `parent/child`. Omit tags to list all indexed documents.
- `mdoracle check`: Check frontmatter fields, tag names, relative file paths, Markdown `#heading` anchors, and `#Lstart-Lend` line ranges.
- `mdoracle tui [--base <REV>]`: Open the terminal viewer against `HEAD` (or `--base <REV>`), watching files and Git refs for changes.

## License

MIT
