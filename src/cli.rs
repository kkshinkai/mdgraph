use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "mdoracle",
    version,
    about = "Index, query, and check tagged Markdown documentation."
)]
pub struct Cli {
    /// Path to mdoracle.yaml or a directory containing it (defaults to upward search from CWD).
    #[arg(short, long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List all defined tags and their descriptions.
    Tags {
        /// Show the number of matching documents alongside each tag.
        #[arg(long)]
        count: bool,
    },

    /// List indexed documents (CWD-relative path and description), optionally filtered by tags.
    List {
        /// Comma-separated tag names to match (union); omit to list all documents.
        #[arg(value_name = "TAG[,TAG...]", value_delimiter = ',')]
        tags: Vec<String>,
    },

    /// Check frontmatter, tag names, relative links, heading anchors, and line ranges.
    Check,

    /// Open the terminal viewer for documents and Git diffs.
    Tui {
        /// Git revision to diff the working tree against (defaults to HEAD for uncommitted changes).
        #[arg(long, default_value = "HEAD", value_name = "REV")]
        base: String,
    },
}
