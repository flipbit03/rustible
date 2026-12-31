//! Clippy reports a playbook's own lints, and none that our generated code
//! causes (T1).
//!
//! `render` puts an `allow` on the `mod` line of every playbook, and an
//! attribute there covers the whole file and every helper file it loads. This
//! runs real clippy on a small crate whose `main.rs` is what `render` returns,
//! and requires exactly the lints planted in its playbooks. One missing means
//! that the `allow` hides a playbook's lints; one more, that a playbook is
//! blamed for what we generate.
//!
//! It needs clippy (`rustup component add clippy`), and fails without it.

// This lays out a scratch crate and runs cargo on the test machine. Vision
// 7.2's `sys` rule governs operations running on a target, not a harness
// exercising the build; see clippy.toml.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use rustible_build::{Discovered, name_of, render};

/// The part of `rustible` that `render`'s registry names. `entry` makes what
/// a playbook uses reachable from the registry, as the real one does.
const STUB: &str = "
pub mod registry {
    pub struct Playbook {
        pub entry: fn(),
    }
    pub struct Named {
        pub name: &'static str,
        pub playbook: &'static Playbook,
    }
}
";

/// What `#[rustible::playbook]` generates, reduced to the stub's fields:
/// every playbook ends with it.
const ENTRY: &str = "
pub static __RUSTIBLE_PLAYBOOK: ::rustible::registry::Playbook =
    ::rustible::registry::Playbook { entry: main };
";

/// The playbooks, by path under `playbooks/`.
const PLAYBOOKS: &[(&str, &str)] = &[
    // Two that share a helper file, each using a function the other does not.
    ("db.rs", "mod helpers;\nfn main() { helpers::for_db(); }\n"),
    (
        "web.rs",
        "mod helpers;\nfn main() { helpers::for_web(); }\n",
    ),
    // One that repeats an entry of the generated `allow`.
    ("quiet.rs", "#![allow(dead_code)]\nfn main() {}\n"),
    // Two whose names are not snake case, which is no mistake.
    ("Mail-Server.rs", "fn main() {}\n"),
    ("_draft.rs", "fn main() {}\n"),
    // One with two lints of its own, and another in a helper only it loads.
    (
        "planted.rs",
        "mod planted_helper;\n\
         fn main() {\n\
             let BadName = empty(&[]);\n\
             println!(\"{} {}\", BadName, planted_helper::empty(&[]));\n\
         }\n\
         fn empty(v: &[u8]) -> bool { v.len() == 0 }\n",
    ),
];

/// The files the playbooks load with `mod`.
const HELPERS: &[(&str, &str)] = &[
    ("helpers.rs", "pub fn for_db() {}\npub fn for_web() {}\n"),
    (
        "planted_helper.rs",
        "pub fn empty(v: &[u8]) -> bool { v.len() == 0 }\n",
    ),
];

#[test]
fn clippy_reports_a_playbooks_own_lints_and_no_others() {
    let scratch = tempfile::tempdir().unwrap();
    // On macOS the temp directory is behind a symlink, and the paths clippy
    // reports are compared with this one.
    let root = scratch.path().canonicalize().unwrap();
    write(
        &root.join("rustible/Cargo.toml"),
        "[package]\nname = \"rustible\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    write(&root.join("rustible/src/lib.rs"), STUB);

    let workspace = root.join("workspace");
    // `[workspace]` keeps cargo from looking for one above the temp directory.
    write(
        &workspace.join("Cargo.toml"),
        "[workspace]\n\n\
         [package]\nname = \"workspace\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [dependencies]\nrustible = { path = \"../rustible\" }\n",
    );
    let dir = workspace.join("playbooks");
    for (file, text) in HELPERS {
        write(&dir.join(file), text);
    }
    let mut found = Vec::new();
    for (file, text) in PLAYBOOKS {
        let path = dir.join(file);
        write(&path, &format!("{text}{ENTRY}"));
        found.push(Discovered {
            name: name_of(&dir, &path),
            path,
        });
    }
    write(
        &workspace.join("src/main.rs"),
        &format!(
            "{}\nfn main() {{ println!(\"{{}}\", PLAYBOOKS.len()); }}\n",
            render(&found)
        ),
    );

    let reported = lints(&workspace);

    let planted = [
        ("clippy::len_zero", "playbooks/planted.rs"),
        ("clippy::len_zero", "playbooks/planted_helper.rs"),
        ("non_snake_case", "playbooks/planted.rs"),
    ]
    .map(|(lint, file)| (lint.to_string(), file.to_string()));
    assert_eq!(reported, BTreeSet::from(planted));
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Every lint `cargo clippy` reports in the crate at `workspace`, with the
/// file it is in, relative to `workspace`.
fn lints(workspace: &Path) -> BTreeSet<(String, String)> {
    let version = cargo_clippy(workspace)
        .arg("--version")
        .output()
        .expect("cargo runs");
    assert!(
        version.status.success(),
        "this test needs clippy: run `rustup component add clippy`\n{}",
        String::from_utf8_lossy(&version.stderr)
    );
    let out = cargo_clippy(workspace)
        .args(["--offline", "--message-format=json"])
        .output()
        .expect("cargo runs");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "cargo clippy failed:\n{}\n{stdout}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut reported = BTreeSet::new();
    for line in stdout.lines() {
        let line: serde_json::Value = serde_json::from_str(line).unwrap();
        let message = &line["message"];
        // Neither cargo's own messages nor rustc's closing "2 warnings
        // emitted" name a lint.
        let Some(lint) = message["code"]["code"].as_str() else {
            continue;
        };
        for span in message["spans"].as_array().unwrap() {
            if span["is_primary"] == true {
                let file = Path::new(span["file_name"].as_str().unwrap());
                let file = file.strip_prefix(workspace).unwrap_or(file);
                reported.insert((lint.to_string(), file.display().to_string()));
            }
        }
    }
    reported
}

/// `cargo clippy` in `workspace`, with nothing of how this test was itself
/// built or run: flags, a target directory or a clippy configuration from the
/// environment would change what it reports, or make it wait on another cargo.
fn cargo_clippy(workspace: &Path) -> Command {
    let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if (name.starts_with("CARGO_") && name != "CARGO_HOME") || name.starts_with("CLIPPY_") {
            cmd.env_remove(&key);
        }
    }
    cmd.arg("clippy")
        .current_dir(workspace)
        .env("CARGO_TARGET_DIR", workspace.join("target"))
        // Set, even to nothing, it overrides RUSTFLAGS and every `rustflags`
        // in the user's cargo configuration.
        .env("CARGO_ENCODED_RUSTFLAGS", "");
    cmd
}
