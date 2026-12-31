//! `rustible fmt`: `cargo fmt` for the whole workspace, playbooks included.
//!
//! `cargo fmt` starts from Cargo's targets and follows `mod`. What declares
//! the playbooks is the registry `build.rs` writes to `OUT_DIR`, which it
//! never reads, so on its own it skips every one and says nothing. This runs
//! it with every `.rs` file under `playbooks/` named as well. The formatting,
//! the output and the messages stay `cargo fmt`'s own.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use clap::Args;

use crate::EXIT_ERROR;
use crate::workspace::Workspace;

/// Format the workspace, or check that it is formatted.
#[derive(Args, Debug)]
pub struct FmtArgs {
    /// Change no file: print what would change, and exit 1 if anything
    /// would.
    #[arg(long)]
    check: bool,
}

/// Run `rustible fmt`, and return the exit code.
pub fn run(ws: &Workspace, args: &FmtArgs) -> Result<u8> {
    let playbooks = playbook_files(ws)?;
    let mut cargo = Command::new("cargo");
    cargo.arg("fmt").current_dir(&ws.root);
    if args.check {
        cargo.arg("--check");
    }
    if !playbooks.is_empty() {
        cargo.arg("--").args(playbooks);
    }
    let status = cargo.status().context("running `cargo fmt`")?;
    Ok(if status.success() { 0 } else { EXIT_ERROR })
}

/// Every `.rs` file under `playbooks/`, relative to the workspace root and
/// sorted; none when there is no such directory. Each path starts with
/// `playbooks/`, so none can be taken for an option.
fn playbook_files(ws: &Workspace) -> Result<Vec<PathBuf>> {
    let dir = ws.playbooks_dir();
    let mut files = Vec::new();
    if dir.is_dir() {
        walk(&dir, &mut files)?;
    }
    files.sort();
    Ok(files
        .iter()
        .map(|f| f.strip_prefix(&ws.root).unwrap_or(f).to_path_buf())
        .collect())
}

/// The files playbook discovery looks at (`walk` in `rustible-build`),
/// whether or not they hold a playbook: a helper is formatted too. Like
/// discovery, it skips symlinks, which can loop or lead out of the workspace.
fn walk(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    let reading = || format!("reading {}", dir.display());
    for entry in std::fs::read_dir(dir).with_context(reading)? {
        let entry = entry.with_context(reading)?;
        let path = entry.path();
        // The entry's own type: a symlink is a symlink, not what it names.
        let kind = entry
            .file_type()
            .with_context(|| format!("reading {}", path.display()))?;
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            walk(&path, files)?;
        } else if path.extension().is_some_and(|x| x == "rs") {
            files.push(path);
        }
    }
    Ok(())
}
