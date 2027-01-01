//! `rustible playbook build`: build playbooks for the targets named on the
//! command line, and stop there. The build is `playbook run`'s own
//! (`Cargo::build`); only where the targets come from differs.

use std::path::Path;

use anyhow::Result;
use clap::builder::PossibleValuesParser;
use clap::{ArgGroup, Args};
use rustible_build::DiscoverError;

use crate::describe::Cargo;
use crate::transport::TRIPLES;
use crate::usage;
use crate::workspace::Workspace;

/// What to build, and for which targets.
#[derive(Args, Debug)]
#[command(group(ArgGroup::new("what").required(true).args(["playbook", "all"])))]
pub struct BuildArgs {
    /// Playbook file (`playbooks/demo/mc.rs`) or name (`demo/mc`).
    pub playbook: Option<String>,
    /// Every playbook, in one binary: a check that they all build, not
    /// something to ship.
    #[arg(long)]
    pub all: bool,
    /// Target to build for; repeat it for more than one.
    #[arg(
        long = "target",
        value_name = "TRIPLE",
        required = true,
        value_parser = PossibleValuesParser::new(TRIPLES)
    )]
    pub targets: Vec<String>,
}

/// The playbook to build, or `None` for all of them. What can be refused
/// without compiling is refused here. `needs_zig` asks this first, so none of
/// it costs a zig download.
pub fn selection(ws: &Workspace, args: &BuildArgs) -> Result<Option<String>> {
    let dir = ws.playbooks_dir();
    let Some(playbook) = &args.playbook else {
        // A build that goes ahead warns of each symlink by itself, from the
        // workspace's build script. One refused here never gets that far.
        let mut refusal = format!("no playbooks under {}", dir.display());
        let ignored = |p: &Path| refusal += &format!("\n  ignoring symlink {}", p.display());
        if !dir.is_dir() || rustible_build::scan_with(&dir, ignored)?.is_empty() {
            return Err(usage(refusal));
        }
        return Ok(None);
    };
    let name = ws
        .playbook_name(playbook)
        .map_err(|e| usage(format!("{e:#}")))?;
    match rustible_build::select_one(&dir, &name) {
        Ok(_) => Ok(Some(name)),
        // The file exists, or `playbook_name` would have refused it.
        Err(DiscoverError::UnknownSelection { .. }) => Err(usage(format!(
            "`{name}` is not a playbook: {} has no #[rustible::playbook] function",
            ws.playbook_file(&name)
        ))),
        Err(e) => Err(e.into()),
    }
}

/// Run `rustible playbook build`, and return the exit code.
pub async fn run(ws: &Workspace, args: BuildArgs) -> Result<u8> {
    let selected = selection(ws, &args)?;
    let mut targets: Vec<String> = Vec::new();
    for t in args.targets {
        if !targets.contains(&t) {
            targets.push(t);
        }
    }
    let cargo = Cargo::load(ws).await?;
    cargo.build(selected.as_deref(), &targets).await?;
    // Nothing for `--all`: a path on stdout would be taken for a binary to
    // ship, and that one holds every playbook.
    if selected.is_some() {
        for t in &targets {
            println!("{}", cargo.dist_bin(t).display());
        }
    }
    Ok(0)
}
