use std::env;
use std::fs;
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use anyhow::Result;
use clap::{CommandFactory, Parser};
use mdoracle::cli::{Cli, Command};
use mdoracle::config::LoadedConfig;
use mdoracle::graph::WorkspaceCatalog;
use mdoracle::render::{RenderMode, render_check, render_list, render_tags};
use mdoracle::tui::run_tui;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            let mut stderr = anstream::stderr();
            let _ = writeln!(stderr, "error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();

    let Some(command) = cli.command else {
        let mut cmd = Cli::command();
        cmd.print_help()?;
        println!();
        return Ok(ExitCode::SUCCESS);
    };

    let raw_cwd = env::current_dir()?;
    let cwd = fs::canonicalize(&raw_cwd).unwrap_or(raw_cwd);
    let loaded = LoadedConfig::load(cli.config.as_deref(), &cwd)?;

    if let Command::Tui { base } = command {
        run_tui(loaded, cli.config, cwd, base)?;
        return Ok(ExitCode::SUCCESS);
    }

    let ws = WorkspaceCatalog::build(loaded)?;

    match command {
        Command::Tags { count } => {
            let mode = RenderMode::detect(std::io::stdout().is_terminal());
            let mut stdout = anstream::stdout();
            write!(stdout, "{}", render_tags(&ws, count, mode))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::List { tags } => {
            let mode = RenderMode::detect(std::io::stdout().is_terminal());
            let output = render_list(&ws, &tags, &cwd, mode)?;
            let mut stdout = anstream::stdout();
            write!(stdout, "{output}")?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Check => {
            if ws.diagnostics.is_empty() {
                let mode = RenderMode::detect(std::io::stdout().is_terminal());
                let mut stdout = anstream::stdout();
                write!(stdout, "{}", render_check(&ws, &cwd, mode))?;
                Ok(ExitCode::SUCCESS)
            } else {
                let mode = RenderMode::detect(std::io::stderr().is_terminal());
                let mut stderr = anstream::stderr();
                write!(stderr, "{}", render_check(&ws, &cwd, mode))?;
                Ok(ExitCode::FAILURE)
            }
        }
        Command::Tui { .. } => unreachable!(),
    }
}
