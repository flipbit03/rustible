//! Build-script helper for Rustible workspaces (vision doc section 9 and
//! `docs/05_SPIKE_PLAYBOOK_DISCOVERY.md`).
//!
//! The generated `build.rs` of a workspace is one line: `rustible_build::discover()`.
//! It walks `playbooks/**/*.rs`, registers every file that carries a function
//! marked `#[rustible::playbook]`, and writes `$OUT_DIR/playbooks.rs` with one
//! `#[path]` module per playbook and a `PLAYBOOKS` registry that the generated
//! `src/main.rs` hands to `rustible::runtime::main`.
//!
//! With `RUSTIBLE_PLAYBOOK=<name>` set *and* the `selected` Cargo feature
//! enabled, only that playbook is included, so a shipped binary carries exactly
//! one playbook and a broken sibling cannot block a run. Without the feature
//! the variable is refused, so a stray export never narrows an IDE or CI build.

#![deny(missing_docs)]
// A build-script helper: it scans a workspace's `playbooks/` directory at
// build time, on the operator's machine. Vision 7.2's `sys` rule is about
// operations running on a target; see clippy.toml.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::fmt;
use std::path::{Path, PathBuf};

/// One playbook file found under `playbooks/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// Path under `playbooks/` without the extension, `/`-separated: `demo/mc`.
    pub name: String,
    /// Absolute path of the file.
    pub path: PathBuf,
}

/// Why discovery stopped. [`discover`] prints one of these as `error: ...`
/// and exits non-zero, so the wording here is what a user reads in `cargo
/// build` output.
#[derive(Debug)]
pub enum DiscoverError {
    /// Reading a directory or a playbook file failed, or writing
    /// `playbooks.rs` did. Carries the path that was being read or, for the
    /// write, `$OUT_DIR`.
    Io(PathBuf, std::io::Error),
    /// A `.rs` file under `playbooks/` does not parse. Finding the marker
    /// attribute needs the syntax tree, so during a full scan a syntax
    /// error anywhere stops the build; that is exactly what
    /// `RUSTIBLE_PLAYBOOK` selection sidesteps by parsing one file.
    Parse {
        /// The file that did not parse.
        path: PathBuf,
        /// 1-based line, from `syn`'s span.
        line: usize,
        /// 1-based column: `syn` counts columns from 0, and this is that
        /// plus one, to match how editors and rustc report a position.
        col: usize,
        /// `syn`'s own message, unchanged.
        msg: String,
    },
    /// A file carries more than one `#[rustible::playbook]` function. A
    /// playbook is named by its path, so two in one file would have no way
    /// to be told apart in the registry.
    TwoMarkers {
        /// The file with the extra markers.
        path: PathBuf,
        /// Every marked function name in it, in source order.
        fns: Vec<String>,
    },
    /// `RUSTIBLE_PLAYBOOK` names something that is not a playbook.
    UnknownSelection {
        /// The value of `RUSTIBLE_PLAYBOOK`.
        wanted: String,
        /// What could have been written instead. Selected mode never parses
        /// the siblings, so these are filenames under `playbooks/` and may
        /// include a file that carries no marker. When the named file does
        /// exist but has no marker, this holds one sentence saying so
        /// rather than a list of names.
        available: Vec<String>,
    },
    /// `RUSTIBLE_PLAYBOOK` is set without the `selected` Cargo feature;
    /// carries its value. Refused rather than honored, because a variable
    /// left exported in a shell would otherwise quietly narrow every IDE
    /// and CI build to a single playbook.
    SelectedWithoutFeature(String),
}

impl fmt::Display for DiscoverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiscoverError::Io(p, e) => write!(f, "reading {}: {e}", p.display()),
            DiscoverError::Parse {
                path,
                line,
                col,
                msg,
            } => {
                write!(
                    f,
                    "playbook file {}:{line}:{col} does not parse: {msg}",
                    path.display()
                )
            }
            DiscoverError::TwoMarkers { path, fns } => write!(
                f,
                "playbook file {} has {} functions marked #[rustible::playbook] ({}); a playbook file has exactly one",
                path.display(),
                fns.len(),
                fns.join(", ")
            ),
            DiscoverError::UnknownSelection { wanted, available } => write!(
                f,
                "RUSTIBLE_PLAYBOOK=`{wanted}` does not name a playbook; available: {}",
                if available.is_empty() {
                    "(none)".to_string()
                } else {
                    available.join(", ")
                }
            ),
            DiscoverError::SelectedWithoutFeature(name) => write!(
                f,
                "RUSTIBLE_PLAYBOOK=`{name}` is set but the `selected` Cargo feature is not enabled. \
                 The rustible CLI passes `--features selected` with it; an IDE or CI build must not set \
                 RUSTIBLE_PLAYBOOK at all (vision doc section 9)."
            ),
        }
    }
}

impl std::error::Error for DiscoverError {}

/// Entry point for a workspace's `build.rs`. Prints cargo directives, and on
/// error prints the message and exits non-zero so cargo shows it.
pub fn discover() {
    println!("cargo:rerun-if-env-changed=RUSTIBLE_PLAYBOOK");
    if let Err(e) = discover_inner() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// How a build script reports a symlink it passes over: cargo reads the
/// directive on its stdout and shows the author a warning.
fn warn_through_cargo(symlink: &Path) {
    println!(
        "cargo:warning=ignoring symlink {} under playbooks/",
        symlink.display()
    );
}

fn discover_inner() -> Result<(), DiscoverError> {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let selected = std::env::var("RUSTIBLE_PLAYBOOK")
        .ok()
        .filter(|s| !s.is_empty());
    let feature_on = std::env::var_os("CARGO_FEATURE_SELECTED").is_some();
    if let (Some(name), false) = (&selected, feature_on) {
        return Err(DiscoverError::SelectedWithoutFeature(name.clone()));
    }

    let dir = root.join("playbooks");
    let chosen = match selected.as_deref() {
        // Selected mode touches only the one file: a sibling with a syntax
        // error cannot block the run, and saving a sibling does not rebuild.
        Some(name) => {
            let d = select_one_with(&dir, name, &mut warn_through_cargo)?;
            println!("cargo:rerun-if-changed={}", d.path.display());
            vec![d]
        }
        None => {
            println!("cargo:rerun-if-changed=playbooks");
            if dir.is_dir() {
                scan_with(&dir, warn_through_cargo)?
            } else {
                println!(
                    "cargo:warning=no `playbooks/` directory in {}; zero playbooks registered",
                    root.display()
                );
                Vec::new()
            }
        }
    };
    let code = render(&chosen);
    std::fs::write(out_dir.join("playbooks.rs"), code)
        .map_err(|e| DiscoverError::Io(out_dir.clone(), e))?;
    Ok(())
}

/// Resolve one playbook by name without parsing its siblings. An unknown
/// name lists the `.rs` files that exist (by name, unparsed).
pub fn select_one(dir: &Path, name: &str) -> Result<Discovered, DiscoverError> {
    select_one_with(dir, name, &mut |_| {})
}

fn select_one_with(
    dir: &Path,
    name: &str,
    on_symlink: &mut dyn FnMut(&Path),
) -> Result<Discovered, DiscoverError> {
    let path = dir.join(format!("{name}.rs"));
    if !path.is_file() {
        let mut files = Vec::new();
        if dir.is_dir() {
            walk(dir, &mut files, on_symlink)?;
        }
        files.sort();
        let available = files.iter().map(|p| name_of(dir, p)).collect();
        return Err(DiscoverError::UnknownSelection {
            wanted: name.to_string(),
            available,
        });
    }
    let marked = parse_one(&path)?;
    match marked.len() {
        1 => Ok(Discovered {
            name: name.to_string(),
            path,
        }),
        0 => Err(DiscoverError::UnknownSelection {
            wanted: name.to_string(),
            available: vec![format!(
                "({name}.rs exists but has no #[rustible::playbook] function)"
            )],
        }),
        _ => Err(DiscoverError::TwoMarkers { path, fns: marked }),
    }
}

/// A playbook's registry name: its path under `dir` without the extension,
/// `/`-separated. Shared with the CLI so `playbook create` names files the
/// way the registry will.
pub fn name_of(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir)
        .unwrap_or(path)
        .with_extension("")
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Parse one file and return the names of its marked functions.
fn parse_one(path: &Path) -> Result<Vec<String>, DiscoverError> {
    let src =
        std::fs::read_to_string(path).map_err(|e| DiscoverError::Io(path.to_path_buf(), e))?;
    let file = syn::parse_file(&src).map_err(|e| {
        let span = e.span().start();
        DiscoverError::Parse {
            path: path.to_path_buf(),
            line: span.line,
            col: span.column + 1,
            msg: e.to_string(),
        }
    })?;
    Ok(marked_fns(&file))
}

/// Walk `dir` recursively and return every playbook file, sorted by name.
/// A symlink is passed over in silence; [`scan_with`] reports each one.
pub fn scan(dir: &Path) -> Result<Vec<Discovered>, DiscoverError> {
    scan_with(dir, |_| {})
}

/// [`scan`], calling `on_symlink` with the path of each symlink it passes
/// over. Reporting it is the caller's: a build script talks to cargo on its
/// stdout, and any other program has its own use for that.
pub fn scan_with(
    dir: &Path,
    mut on_symlink: impl FnMut(&Path),
) -> Result<Vec<Discovered>, DiscoverError> {
    let mut files = Vec::new();
    walk(dir, &mut files, &mut on_symlink)?;
    files.sort();
    let mut found = Vec::new();
    for path in files {
        let marked = parse_one(&path)?;
        match marked.len() {
            0 => {}
            1 => found.push(Discovered {
                name: name_of(dir, &path),
                path: path.clone(),
            }),
            _ => return Err(DiscoverError::TwoMarkers { path, fns: marked }),
        }
    }
    Ok(found)
}

fn walk(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    on_symlink: &mut dyn FnMut(&Path),
) -> Result<(), DiscoverError> {
    let entries = std::fs::read_dir(dir).map_err(|e| DiscoverError::Io(dir.to_path_buf(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| DiscoverError::Io(dir.to_path_buf(), e))?;
        let path = entry.path();
        // Never follow symlinks: a link to an ancestor would recurse forever,
        // and a link outside `playbooks/` would register foreign files.
        let meta =
            std::fs::symlink_metadata(&path).map_err(|e| DiscoverError::Io(path.clone(), e))?;
        if meta.file_type().is_symlink() {
            on_symlink(&path);
            continue;
        }
        if meta.is_dir() {
            walk(&path, out, on_symlink)?;
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// Names of functions carrying `#[rustible::playbook(..)]` or `#[playbook(..)]`.
fn marked_fns(file: &syn::File) -> Vec<String> {
    file.items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Fn(f) if f.attrs.iter().any(is_playbook_attr) => {
                Some(f.sig.ident.to_string())
            }
            _ => None,
        })
        .collect()
}

fn is_playbook_attr(attr: &syn::Attribute) -> bool {
    let segs: Vec<String> = attr
        .path()
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    matches!(segs.as_slice(), [p] if p == "playbook")
        || matches!(segs.as_slice(), [r, p] if r == "rustible" && p == "playbook")
}

/// Apply `RUSTIBLE_PLAYBOOK` selection.
pub fn select(
    found: Vec<Discovered>,
    selected: Option<&str>,
) -> Result<Vec<Discovered>, DiscoverError> {
    match selected {
        None => Ok(found),
        Some(wanted) => {
            let available: Vec<String> = found.iter().map(|d| d.name.clone()).collect();
            let chosen: Vec<Discovered> = found.into_iter().filter(|d| d.name == wanted).collect();
            if chosen.is_empty() {
                Err(DiscoverError::UnknownSelection {
                    wanted: wanted.to_string(),
                    available,
                })
            } else {
                Ok(chosen)
            }
        }
    }
}

/// The Rust source of `$OUT_DIR/playbooks.rs`.
pub fn render(found: &[Discovered]) -> String {
    let mut code = String::from("// Generated by rustible-build. Do not edit.\n");
    let mut registry = String::from(
        "#[allow(clippy::type_complexity)]\npub static PLAYBOOKS: &[::rustible::registry::Named] = &[\n",
    );
    for d in found {
        let ident = module_ident(&d.name);
        // An attribute on a `mod` line covers the whole playbook and every
        // helper file it loads, so this allows only what our own generated
        // code causes. Never `clippy::all` or `non_snake_case`, which hide
        // the author's own mistakes; `module_ident` is what keeps `ident`
        // in snake case.
        // - `dead_code`: playbooks that share a `mod helpers;` each compile
        //   it, and each would warn about what only another one uses;
        // - `clippy::duplicate_mod`: the same shared file, loaded twice;
        // - `clippy::duplicated_attributes`: a playbook's own
        //   `#![allow(dead_code)]` repeats this line's.
        // `tests/clippy.rs` fails without any one of these, and with either
        // of those two.
        code.push_str(&format!(
            "#[allow(dead_code, clippy::duplicate_mod, clippy::duplicated_attributes)]\n\
             #[path = {:?}]\npub mod {ident};\n",
            d.path.display()
        ));
        registry.push_str(&format!(
            "    ::rustible::registry::Named {{ name: {:?}, playbook: &{ident}::__RUSTIBLE_PLAYBOOK }},\n",
            d.name
        ));
    }
    registry.push_str("];\n");
    code + &registry
}

/// A valid module identifier for a playbook name, in what rustc's
/// `non_snake_case` lint calls snake case: the name's ASCII letters and
/// digits, lowercase, with one `_` for whatever stands between them. A short
/// hash of the exact name is appended, to tell apart names that differ only
/// in case or in what stands between the words: `Web` and `web`, or `a-b` and
/// `a/b`. Two such names with the same hash are very unlikely, and fail the
/// build, which then defines one module twice.
pub fn module_ident(name: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    // The lint rejects a capital, and a `__` anywhere but at the start.
    let mut words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    words.push(format!("{:06x}", h & 0xff_ffff));
    format!("__pb_{}", words.join("_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        for (rel, content) in files {
            let p = t.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        t
    }

    const PB: &str = "use rustible::prelude::*;\n#[rustible::playbook(hosts = \"local\")]\nfn main(ctx: &mut Ctx) -> Result<()> { Ok(()) }\n";

    #[test]
    fn finds_nested_marked_files_and_names_them() {
        let t = tree(&[
            ("cadu/a.rs", PB),
            ("ops/deploy/b.rs", PB),
            ("top.rs", PB),
            ("cadu/util.rs", "pub fn helper() {}"),
        ]);
        let found = scan(t.path()).unwrap();
        let names: Vec<_> = found.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["cadu/a", "ops/deploy/b", "top"]);
    }

    #[test]
    fn bare_playbook_attribute_counts() {
        let t = tree(&[(
            "x.rs",
            "use rustible::playbook;\n#[playbook(hosts = \"local\")]\nfn main(ctx: &mut Ctx) -> Result<()> { Ok(()) }\n",
        )]);
        assert_eq!(scan(t.path()).unwrap().len(), 1);
    }

    #[test]
    fn attribute_in_comment_or_string_is_ignored() {
        let t = tree(&[(
            "x.rs",
            "// #[rustible::playbook(hosts = \"x\")]\nfn main() { let _s = \"#[rustible::playbook]\"; }\n",
        )]);
        assert!(scan(t.path()).unwrap().is_empty());
    }

    #[test]
    fn two_markers_in_one_file_is_an_error_naming_the_file() {
        let t = tree(&[(
            "two.rs",
            "#[rustible::playbook(hosts = \"a\")]\nfn main() {}\n#[playbook(hosts = \"b\")]\nfn main2() {}\n",
        )]);
        let e = scan(t.path()).unwrap_err().to_string();
        assert!(
            e.contains("two.rs") && e.contains("2 functions") && e.contains("main, main2"),
            "{e}"
        );
    }

    #[test]
    fn syntax_error_names_file_line_col() {
        let t = tree(&[("bad.rs", "fn main() {\n    let x = ;\n}\n")]);
        let e = scan(t.path()).unwrap_err().to_string();
        assert!(
            e.contains("bad.rs:2:13") && e.contains("does not parse"),
            "{e}"
        );
    }

    #[test]
    fn selection_filters_and_unknown_lists_available() {
        let t = tree(&[("a.rs", PB), ("b.rs", PB)]);
        let found = scan(t.path()).unwrap();
        assert_eq!(select(found.clone(), Some("a")).unwrap().len(), 1);
        let e = select(found, Some("zzz")).unwrap_err().to_string();
        assert!(e.contains("available: a, b"), "{e}");
    }

    #[test]
    fn render_emits_path_modules_and_registry() {
        let d = Discovered {
            name: "demo/mc".into(),
            path: "/abs/playbooks/demo/mc.rs".into(),
        };
        let code = render(&[d]);
        let ident = module_ident("demo/mc");
        assert!(
            code.contains(&format!(
                "#[path = \"/abs/playbooks/demo/mc.rs\"]\npub mod {ident};"
            )),
            "{code}"
        );
        assert!(
            code.contains(&format!(
                "Named {{ name: \"demo/mc\", playbook: &{ident}::__RUSTIBLE_PLAYBOOK }}"
            )),
            "{code}"
        );
    }

    #[test]
    fn module_idents_are_ascii_and_tell_separators_apart() {
        for n in [
            "a-b",
            "a_b",
            "a/b",
            "my playbook",
            "deploy@prod",
            "x.y",
            "café/Ünïcode",
        ] {
            let id = module_ident(n);
            assert!(
                id.starts_with("__pb_")
                    && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{id}"
            );
        }
        assert_ne!(module_ident("a-b"), module_ident("a_b"));
        assert_ne!(module_ident("a/b"), module_ident("a_b"));
    }

    #[test]
    fn module_idents_are_snake_case_and_tell_case_apart() {
        let same_but_for_case = ["web/site", "Web/Site", "web/Site", "WEB/SITE"].map(module_ident);
        for id in &same_but_for_case {
            assert!(id.starts_with("__pb_web_site_"), "{id}");
        }
        let distinct: std::collections::BTreeSet<_> = same_but_for_case.iter().collect();
        assert_eq!(distinct.len(), same_but_for_case.len(), "{distinct:?}");

        // A `__` past the start is not snake case to rustc either.
        for n in ["_draft", "a--b", "a/_b", "x_", "日本"] {
            let id = module_ident(n);
            assert!(!id.trim_start_matches('_').contains("__"), "{n}: {id}");
        }
    }

    #[test]
    fn selected_mode_ignores_a_broken_sibling() {
        let t = tree(&[
            ("cadu/a.rs", PB),
            ("ops/wip.rs", "fn main() {\n    let x = ;\n"),
        ]);
        assert!(scan(t.path()).is_err(), "full scan sees the syntax error");
        let d = select_one(t.path(), "cadu/a").unwrap();
        assert_eq!(d.name, "cadu/a");
    }

    #[test]
    fn select_one_unknown_lists_files_without_parsing() {
        let t = tree(&[("a.rs", PB), ("ops/wip.rs", "fn main() {\n    let x = ;\n")]);
        let e = select_one(t.path(), "nope").unwrap_err().to_string();
        assert!(e.contains("available: a, ops/wip"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_directories_are_skipped_not_followed() {
        let t = tree(&[("a.rs", PB)]);
        std::os::unix::fs::symlink(t.path(), t.path().join("loop")).unwrap();
        let mut skipped = Vec::new();
        let found = scan_with(t.path(), |p| skipped.push(p.to_path_buf())).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(skipped, [t.path().join("loop")]);
    }

    /// A build script reports a symlink as the directive cargo shows, and on
    /// stdout, the only place cargo reads one. `discover` takes its input from
    /// the environment and prints, so this runs itself again, as the script.
    #[cfg(unix)]
    #[test]
    fn a_build_script_tells_cargo_of_a_symlink() {
        const ROOT: &str = "RUSTIBLE_BUILD_TEST_ROOT";
        if std::env::var_os(ROOT).is_some() {
            return discover();
        }
        let t = tree(&[("playbooks/a.rs", PB)]);
        let link = t.path().join("playbooks/linked.rs");
        std::os::unix::fs::symlink(t.path().join("playbooks/a.rs"), &link).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("tests::a_build_script_tells_cargo_of_a_symlink")
            .env(ROOT, t.path())
            .env("CARGO_MANIFEST_DIR", t.path())
            .env("OUT_DIR", t.path())
            .env_remove("RUSTIBLE_PLAYBOOK")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let warning = format!(
            "cargo:warning=ignoring symlink {} under playbooks/",
            link.display()
        );
        assert_eq!(
            stdout.lines().filter(|l| *l == warning).count(),
            1,
            "{stdout}"
        );
    }
}
