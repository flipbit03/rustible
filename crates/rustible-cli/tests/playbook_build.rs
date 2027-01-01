//! `rustible playbook build`: what it refuses, and what it prints (T1).
//!
//! No zig and no network: the only programs on `PATH` are stand-ins that log
//! being called (`testdata/playbook_build`). The job `Build: cross-compile
//! (example workspace)` builds with the real ones.

// These drive the built `rustible` binary and lay out fixture workspaces on
// the test machine. Vision 7.2's `sys` rule governs operations running on a
// target, not a harness exercising the CLI; see clippy.toml.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LINUX: &str = "x86_64-unknown-linux-musl";
const LINUX_ARM: &str = "aarch64-unknown-linux-musl";
const MAC_ARM: &str = "aarch64-apple-darwin";
const MAC: &str = "x86_64-apple-darwin";

const PLAYBOOK: &str = "#[rustible::playbook(hosts = \"a\")]\nfn main() {}\n";

/// The stand-ins. Files, not written by the tests: a test that starts a
/// process while another writes an executable can leave it "text file busy".
const STUBS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/playbook_build");

/// A temporary directory holding a workspace, a home and the stubs' log.
struct Bench {
    _tmp: tempfile::TempDir,
    /// Its path with no symlink in it, which macOS's has: a program started
    /// in it is told this one.
    root: PathBuf,
}

impl Bench {
    /// A workspace with these files under `playbooks/`, and no others.
    fn new(playbooks: &[(&str, &str)]) -> Bench {
        let tmp = tempfile::tempdir().unwrap();
        let b = Bench {
            root: tmp.path().canonicalize().unwrap(),
            _tmp: tmp,
        };
        fs::create_dir_all(b.path("ws")).unwrap();
        fs::create_dir_all(b.path("home")).unwrap();
        fs::write(b.path("ws/rustible.toml"), "").unwrap();
        for (rel, text) in playbooks {
            let path = b.path("ws/playbooks").join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        b
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// `rustible` on a machine with no zig, its home empty.
    fn rustible(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustible"));
        cmd.args(args)
            .current_dir(cwd)
            .env_clear()
            .env("HOME", self.path("home"))
            .env("PATH", format!("{STUBS}/bin"))
            .env("STUB_LOG", self.path("ran"))
            .env("STUB_WS", self.path("ws"))
            .env("STUB_CARGO_EXIT", "0");
        cmd
    }

    /// `rustible playbook build <args>`, from the workspace root.
    fn build(&self, args: &[&str]) -> Output {
        let args = [&["playbook", "build"], args].concat();
        self.rustible(&self.path("ws"), &args).output().unwrap()
    }

    /// `rustible` on a machine that has a zig, so a build goes on to cargo.
    fn with_zig(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut cmd = self.rustible(cwd, args);
        cmd.env("RUSTIBLE_ZIG", format!("{STUBS}/zig"));
        cmd
    }

    /// The lines of what ran that start with `prefix`.
    fn ran(&self, prefix: &str) -> Vec<String> {
        fs::read_to_string(self.path("ran"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with(prefix))
            .map(Into::into)
            .collect()
    }

    /// The one `cargo build` that ran, which was given this workspace's
    /// manifest.
    #[track_caller]
    fn cargo_build(&self) -> String {
        let ran = self.ran("cargo build");
        assert_eq!(ran.len(), 1, "{ran:?}");
        let manifest = format!("--manifest-path {}", self.path("ws/Cargo.toml").display());
        assert!(ran[0].contains(&manifest), "no {manifest} in: {ran:?}");
        ran.into_iter().next().unwrap()
    }

    fn dist(&self, triple: &str) -> String {
        format!("{}/target/{triple}/dist/infra\n", self.path("ws").display())
    }

    /// Refused with this code and message, before anything was run or
    /// fetched, and with nothing on stdout.
    #[track_caller]
    fn assert_refused(&self, out: &Output, code: i32, says: &[&str]) {
        let err = stderr(out);
        assert_eq!(out.status.code(), Some(code), "{err}");
        for s in says {
            assert!(err.contains(s), "no {s:?} in: {err}");
        }
        assert_eq!(stdout(out), "");
        assert_eq!(self.ran(""), [""; 0], "ran something: {err}");
        assert!(!self.path("home/.cache/rustible/zig").exists(), "{err}");
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_wrong_command_line_is_refused() {
    let b = Bench::new(&[("site.rs", PLAYBOOK)]);
    for (args, says) in [
        (&["--target", LINUX][..], &["<PLAYBOOK|--all>"][..]),
        (
            &["site", "--all", "--target", LINUX],
            &["cannot be used with '--all'"],
        ),
        (
            &["--all", "site", "--target", LINUX],
            &["'--all' cannot be used with"],
        ),
        (&["site"], &["--target <TRIPLE>"]),
        (&["--all"], &["--target <TRIPLE>"]),
        (
            &["--all", "--target", "nope"],
            &["nope", LINUX, LINUX_ARM, MAC_ARM, MAC],
        ),
        (
            &["--all", "--target", LINUX, "--inventory", "hosts.kdl"],
            &["--inventory does not apply to `playbook build`"],
        ),
        (
            &["site", "--target", LINUX, "--inventory", "hosts.kdl"],
            &["--inventory does not apply to `playbook build`"],
        ),
    ] {
        b.assert_refused(&b.build(args), 3, says);
    }
}

#[test]
fn a_name_that_is_not_a_playbook_is_refused() {
    let b = Bench::new(&[("site.rs", PLAYBOOK), ("web/helpers.rs", "pub fn f() {}\n")]);
    b.assert_refused(
        &b.build(&["nope", "--target", LINUX]),
        3,
        &["no playbook `nope`"],
    );
    b.assert_refused(
        &b.build(&["web/helpers", "--target", LINUX]),
        3,
        &[
            "`web/helpers` is not a playbook",
            "playbooks/web/helpers.rs has no #[rustible::playbook]",
        ],
    );
}

/// A CI job pointed at the wrong directory must not pass.
#[test]
fn all_of_no_playbooks_is_refused() {
    let none = Bench::new(&[]);
    let helper_only = Bench::new(&[("helpers.rs", "pub fn f() {}\n")]);
    for b in [none, helper_only] {
        b.assert_refused(
            &b.build(&["--all", "--target", LINUX]),
            3,
            &["no playbooks under", "ws/playbooks"],
        );
    }
}

#[test]
fn outside_a_workspace_it_says_what_playbook_list_says() {
    let b = Bench::new(&[]);
    fs::create_dir(b.path("elsewhere")).unwrap();
    let run = |args: &[&str]| {
        b.rustible(&b.path("elsewhere"), args)
            .output()
            .expect("running rustible")
    };
    let list = run(&["playbook", "list"]);
    let build = run(&["playbook", "build", "--all", "--target", LINUX]);
    b.assert_refused(&build, 3, &["no rustible.toml"]);
    assert_eq!(stderr(&build), stderr(&list));
}

/// A playbook that does not parse is a failed build and not a wrong command
/// line, and nothing needs compiling to say so.
#[test]
fn a_playbook_that_does_not_parse_fails_by_name() {
    let b = Bench::new(&[("site.rs", PLAYBOOK), ("web/broken.rs", "fn main() {\n")]);
    for what in ["--all", "web/broken"] {
        b.assert_refused(
            &b.build(&[what, "--target", LINUX]),
            1,
            &["playbooks/web/broken.rs:", "does not parse"],
        );
    }
}

/// stdout is the paths and nothing else, whatever rustup and cargo print
/// there, so `bin=$(rustible playbook build …)` works. They are absolute:
/// the caller can be anywhere.
#[test]
fn a_named_build_prints_only_the_paths() {
    let b = Bench::new(&[
        ("web/site.rs", PLAYBOOK),
        // Not this one's problem.
        ("broken.rs", "fn main() {"),
    ]);
    // Not in alphabetical order, which is not the order to print them in.
    let args = ["playbook", "build", "site.rs", "--target", LINUX];
    let args = [&args[..], &["--target", LINUX_ARM, "--target", LINUX]].concat();
    let cwd = b.path("ws/playbooks/web");
    let out = b.with_zig(&cwd, &args).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), b.dist(LINUX) + &b.dist(LINUX_ARM));
    for noise in ["noise from rustup", "noise from a proc macro"] {
        assert!(stderr(&out).contains(noise), "{}", stderr(&out));
    }

    // Each target once, and that playbook alone.
    let cargo = b.cargo_build();
    for (arg, times) in [
        ("--profile dist", 1),
        ("--features selected", 1),
        ("RUSTIBLE_PLAYBOOK=web/site", 1),
        (LINUX, 1),
        (LINUX_ARM, 1),
    ] {
        assert_eq!(cargo.matches(arg).count(), times, "{arg}: {cargo}");
    }
    assert_eq!(
        b.ran("rustup target add"),
        [format!("rustup target add {LINUX_ARM}")]
    );
}

#[test]
fn all_builds_every_playbook_at_once_and_prints_nothing() {
    let b = Bench::new(&[("site.rs", PLAYBOOK), ("web/other.rs", PLAYBOOK)]);
    let args = ["--workspace", "ws", "playbook", "build"];
    let args = [
        &args[..],
        &["--all", "--target", LINUX, "--target", LINUX_ARM],
    ]
    .concat();
    let out = b.with_zig(&b.root, &args).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "");

    let cargo = b.cargo_build();
    for arg in ["--profile dist", LINUX, LINUX_ARM] {
        assert!(cargo.contains(arg), "no {arg} in: {cargo}");
    }
    assert!(!cargo.contains("selected"), "{cargo}");
    assert!(!cargo.contains("RUSTIBLE_PLAYBOOK"), "{cargo}");
}

/// Discovery passes over a symlink and says so, but never on stdout. Where
/// `--all` goes on to build, the workspace's build script says it, which the
/// stand-in cargo does not run; where it is refused, the refusal does.
#[test]
fn a_symlink_under_playbooks_never_reaches_stdout() {
    use std::os::unix::fs::symlink;

    let b = Bench::new(&[("site.rs", PLAYBOOK)]);
    let link = b.path("ws/playbooks/linked.rs");
    symlink(b.path("ws/playbooks/site.rs"), &link).unwrap();
    let ignoring = format!("ignoring symlink {}", link.display());

    let args = ["playbook", "list"];
    let list = b.rustible(&b.path("ws"), &args).output().unwrap();
    assert_eq!(list.status.code(), Some(0), "{}", stderr(&list));
    assert_eq!(stdout(&list), "site  playbooks/site.rs\n");
    assert_eq!(
        stderr(&list),
        format!("warning: {ignoring} under playbooks/\n")
    );

    let args = ["playbook", "build", "--all", "--target", LINUX];
    let all = b.with_zig(&b.path("ws"), &args).output().unwrap();
    assert_eq!(all.status.code(), Some(0), "{}", stderr(&all));
    assert_eq!(stdout(&all), "");
    assert!(!stderr(&all).contains("symlink"), "{}", stderr(&all));

    // Only the link is left.
    fs::remove_file(b.path("ran")).unwrap();
    fs::remove_file(b.path("ws/playbooks/site.rs")).unwrap();
    let all = b.build(&["--all", "--target", LINUX]);
    b.assert_refused(&all, 3, &["no playbooks under", &ignoring]);
    assert_eq!(stderr(&all).matches("symlink").count(), 1);
}

#[test]
fn a_failed_build_exits_1_and_prints_no_path() {
    let b = Bench::new(&[("site.rs", PLAYBOOK)]);
    for what in ["site", "--all"] {
        let args = ["playbook", "build", what, "--target", LINUX];
        let mut cmd = b.with_zig(&b.path("ws"), &args);
        let out = cmd.env("STUB_CARGO_EXIT", "101").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(
            stderr(&out).contains("cargo build failed"),
            "{}",
            stderr(&out)
        );
        assert_eq!(stdout(&out), "");
    }
}
