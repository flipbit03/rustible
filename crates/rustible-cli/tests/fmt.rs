//! `rustible fmt` formats the whole workspace, playbooks included (T1).
//!
//! These drive the built binary on scratch workspaces and need rustfmt
//! (`rustup component add rustfmt`). They fail without it.

// These drive the built `rustible` binary and lay out fixture workspaces on
// the test machine. Vision 7.2's `sys` rule governs operations running on a
// target, not a harness exercising the CLI; see clippy.toml.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const UNFORMATTED: &str = "pub fn  f( ) { }\n";
const FORMATTED: &str = "pub fn f() {}\n";

fn run(program: &str, cwd: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap_or_else(|e| panic!("running {program}: {e}"))
}

fn rustible(cwd: &Path, args: &[&str]) -> Output {
    run(env!("CARGO_BIN_EXE_rustible"), cwd, args)
}

/// What a run printed: rustfmt writes its diffs to stdout, and the files it
/// cannot parse to stderr.
fn printed(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

/// A formatted workspace with no dependency, and these files on top.
///
/// Its `rustfmt.toml` is empty, which is rustfmt's default style: with none,
/// rustfmt reads the one in the developer's own config directory.
fn workspace(dir: &Path, files: &[(&str, &str)]) {
    let own = [
        ("rustible.toml", ""),
        (
            "Cargo.toml",
            "[package]\nname = \"infra\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        ("rustfmt.toml", ""),
        ("src/lib.rs", FORMATTED),
    ];
    for (rel, content) in own.iter().chain(files) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

#[track_caller]
fn assert_holds(dir: &Path, files: &[&str], content: &str) {
    for rel in files {
        assert_eq!(fs::read_to_string(dir.join(rel)).unwrap(), content, "{rel}");
    }
}

/// `src/`, a playbook in a nested folder, the helper beside it, and names
/// that a command line or a directory listing could trip over.
const FILES: &[&str] = &[
    "src/lib.rs",
    "playbooks/web/site.rs",
    "playbooks/web/helpers.rs",
    "playbooks/-top.rs",
    "playbooks/two words/.draft.rs",
];

fn unformatted_workspace(dir: &Path) {
    let files: Vec<_> = FILES.iter().map(|rel| (*rel, UNFORMATTED)).collect();
    workspace(dir, &files);
}

#[test]
fn formats_src_and_every_file_under_playbooks() {
    let tmp = tempfile::tempdir().unwrap();
    unformatted_workspace(tmp.path());
    let out = rustible(tmp.path(), &["fmt"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
    assert_holds(tmp.path(), FILES, FORMATTED);
}

#[test]
fn check_fails_until_formatted_and_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    unformatted_workspace(tmp.path());

    let out = rustible(tmp.path(), &["fmt", "--check"]);
    assert_eq!(out.status.code(), Some(1), "{}", printed(&out));
    for rel in FILES {
        assert!(printed(&out).contains(rel), "{rel}: {}", printed(&out));
    }
    assert_holds(tmp.path(), FILES, UNFORMATTED);

    let out = rustible(tmp.path(), &["fmt"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
    let out = rustible(tmp.path(), &["fmt", "--check"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
}

/// The gap `rustible fmt` exists for. If this fails, cargo has closed it.
#[test]
fn cargo_fmt_alone_does_not_see_an_unformatted_playbook() {
    let tmp = tempfile::tempdir().unwrap();
    workspace(tmp.path(), &[("playbooks/web/site.rs", UNFORMATTED)]);
    let out = run("cargo", tmp.path(), &["fmt", "--check"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
    let out = rustible(tmp.path(), &["fmt", "--check"]);
    assert_eq!(out.status.code(), Some(1), "{}", printed(&out));
}

#[test]
fn a_playbook_that_does_not_parse_fails_and_the_others_are_formatted() {
    let tmp = tempfile::tempdir().unwrap();
    let broken = "fn main() {\n    let x = ;\n}\n";
    workspace(
        tmp.path(),
        &[
            ("playbooks/a.rs", UNFORMATTED),
            ("playbooks/broken.rs", broken),
            ("playbooks/z.rs", UNFORMATTED),
        ],
    );
    let out = rustible(tmp.path(), &["fmt"]);
    assert_eq!(out.status.code(), Some(1), "{}", printed(&out));
    assert!(
        printed(&out).contains("playbooks/broken.rs:2:13"),
        "{}",
        printed(&out)
    );
    assert_holds(tmp.path(), &["playbooks/a.rs", "playbooks/z.rs"], FORMATTED);
    assert_holds(tmp.path(), &["playbooks/broken.rs"], broken);
}

/// A link to a file, a link to a directory, and one that would loop.
#[test]
fn symlinks_under_playbooks_are_not_followed() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    workspace(&ws, &[("playbooks/a.rs", UNFORMATTED)]);
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    for rel in ["linked.rs", "in_linked_dir.rs"] {
        fs::write(outside.join(rel), UNFORMATTED).unwrap();
    }
    symlink(outside.join("linked.rs"), ws.join("playbooks/linked.rs")).unwrap();
    symlink(&outside, ws.join("playbooks/linked")).unwrap();
    symlink(&ws, ws.join("playbooks/loop")).unwrap();

    let out = rustible(&ws, &["fmt"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
    assert_holds(&ws, &["playbooks/a.rs"], FORMATTED);
    assert_holds(&outside, &["linked.rs", "in_linked_dir.rs"], UNFORMATTED);
}

#[test]
fn with_no_playbooks_it_formats_src() {
    let tmp = tempfile::tempdir().unwrap();
    let without = tmp.path().join("without");
    workspace(&without, &[("src/lib.rs", UNFORMATTED)]);
    let empty = tmp.path().join("empty");
    workspace(
        &empty,
        &[("src/lib.rs", UNFORMATTED), ("playbooks/.gitkeep", "")],
    );
    for ws in [&without, &empty] {
        let out = rustible(ws, &["fmt"]);
        assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
        assert_holds(ws, &["src/lib.rs"], FORMATTED);
    }
}

/// The workspace is found as `playbook list` finds it, and all of it is
/// formatted wherever the command was run from.
#[test]
fn the_workspace_is_the_enclosing_one_or_the_one_named() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    unformatted_workspace(&ws);
    let out = rustible(&ws.join("playbooks/web"), &["fmt"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
    assert_holds(&ws, FILES, FORMATTED);

    unformatted_workspace(&ws);
    let out = rustible(tmp.path(), &["--workspace", "ws", "fmt"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
    assert_holds(&ws, FILES, FORMATTED);
}

#[test]
fn outside_a_workspace_it_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    workspace(tmp.path(), &[("src/lib.rs", UNFORMATTED)]);
    fs::remove_file(tmp.path().join("rustible.toml")).unwrap();
    for args in [&["fmt"][..], &["--workspace", ".", "fmt"]] {
        let out = rustible(tmp.path(), args);
        assert_eq!(out.status.code(), Some(3), "{}", printed(&out));
        assert!(
            printed(&out).contains("no rustible.toml"),
            "{}",
            printed(&out)
        );
    }
    assert_holds(tmp.path(), &["src/lib.rs"], UNFORMATTED);
}

/// A playbook is formatted in the style of the workspace's `rustfmt.toml`,
/// and read in the edition of its `Cargo.toml`: rustfmt's own default is
/// 2015, which has no `async fn`.
#[test]
fn a_playbook_gets_the_workspaces_style_and_edition() {
    let tmp = tempfile::tempdir().unwrap();
    workspace(
        tmp.path(),
        &[
            ("rustfmt.toml", "hard_tabs = true\n"),
            ("playbooks/a.rs", "async fn f() {\n    g();\n}\n"),
        ],
    );
    let out = rustible(tmp.path(), &["fmt"]);
    assert_eq!(out.status.code(), Some(0), "{}", printed(&out));
    assert_holds(
        tmp.path(),
        &["playbooks/a.rs"],
        "async fn f() {\n\tg();\n}\n",
    );
}

#[test]
fn what_init_and_playbook_create_write_is_formatted() {
    let tmp = tempfile::tempdir().unwrap();
    // As in `workspace`: the default style, not the developer's own.
    fs::write(tmp.path().join("rustfmt.toml"), "").unwrap();
    for args in [
        &["init"][..],
        &["playbook", "create", "playbooks/web/site.rs"],
        &["fmt", "--check"],
    ] {
        let out = rustible(tmp.path(), args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", printed(&out));
    }
}
