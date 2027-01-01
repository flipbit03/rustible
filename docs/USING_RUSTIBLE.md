# Operating Rustible

Everything needed to create a Rustible workspace, write playbooks, describe
machines, and run them. Written for someone — or something — with no prior
exposure to Rustible. If you are an AI agent, read this once, end to end,
before writing a playbook.

Describes current Rustible, and the docs.rs links point at the latest release.
If you are pinned to an older version, read that crate's own docs instead —
`cargo doc -p rustible-std --no-deps --open` renders exactly what you have.

Rustible is new and is not in any model's training data. Nothing here can be
guessed from experience with Ansible, and several things that look like
Ansible behave differently. Those are flagged **⚠️**.

**Contents**

1. [What Rustible is](#1-what-rustible-is)
2. [If you know Ansible](#2-if-you-know-ansible)
3. [Install](#3-install)
4. [The workspace](#4-the-workspace)
5. [The CLI](#5-the-cli)
6. [Describing machines: `hosts.kdl`](#6-describing-machines-hostskdl)
7. [Writing a playbook](#7-writing-a-playbook)
8. [`Ctx`: everything a playbook can do](#8-ctx-everything-a-playbook-can-do)
9. [Reading what a step returns](#9-reading-what-a-step-returns)
10. [Facts](#10-facts)
11. [Variables](#11-variables)
12. [Escalation](#12-escalation)
13. [Operations](#13-operations)
14. [Running, and reading the output](#14-running-and-reading-the-output)
15. [Check mode](#15-check-mode)
16. [When something goes wrong](#16-when-something-goes-wrong)
17. [Writing your own operation](#17-writing-your-own-operation)

---

## 1. What Rustible is

**An Ansible substitute written in Rust.**

A configuration management tool: you describe the state a machine should be
in, and Rustible works out what differs and changes only that. Same job as
Ansible, same ideas — desired state, idempotence, dry runs — with playbooks
that are compiled code rather than YAML.

A playbook is an ordinary Rust file. Running one compiles it to a single
self-contained binary for the target's architecture — static musl on Linux, a
Mach-O linked only against `libSystem` on macOS — copies it over SSH, and runs
it **on the target**. The binary streams results back. Targets need nothing
installed: no Python, no agent, no runtime.

That last point drives most of the design. There is no module library on the
target to call into, so everything a playbook does is compiled into it.

## 2. If you know Ansible

The concepts carry over. The syntax does not.

| Ansible | Rustible |
|---|---|
| `tasks:` in YAML | statements in a Rust `fn` |
| `when: condition` | `if condition { ... }` |
| `loop:` / `with_items:` | `for x in ... { ... }` |
| `register:` then `{{ result.x }}` | the value the step returns |
| `template:` with a `.j2` file | `template!(include_str!("x.j2"), name = value)?` into `file::Copy` — see §13 |
| handlers and `notify:` | `if step.changed { ... }` |
| `become: true` | `escalate = true`, or `ctx.as_root()` |
| `hosts: all` | ⚠️ **there is no `all`** — see §6 |
| `ignore_errors` / `rescue:` / `until:` | catch the `Result` (`.ok()`, `if let Err`, a loop); counted `recovered` — see §14 |
| `failed_when` | match on the `Result` — see §14 |
| a `roles/` entry, reused | a function in `src/lib.rs` — see §7 |
| `include_tasks:`, used once | statements in the playbook — see §7 |
| `--tags` / `--skip-tags` | separate playbooks, or an `if` on a var |
| custom facts | `ctx.sys()` — see §10 |
| module docs on docs.ansible.com | [docs.rs/rustible-std](https://docs.rs/rustible-std) |

⚠️ **Do not transliterate a YAML playbook.** Ansible's `set_fact` and
`delegate_to` have no equivalent because Rust already has `let` and — for
delegation — a separate playbook. `include_role` and `include_tasks` are both
function calls in principle, but they are not the same thing in practice: see
"Where the code goes" in §7 before you decide what becomes a function.

## 3. Install

On the machine you run Rustible *from* (the controller):

```sh
cargo install rustible-cli --locked
```

Keep `--locked`: without it cargo takes the newest dependencies, and one of
them may need a newer Rust than yours.

On the controller: rustup, a C compiler (`cc`, `gcc` or `clang` — cargo uses
it for the workspace, as in any Rust project with a C dependency), and `curl`.
zig (which cross-compiles playbooks for the target architectures) is fetched
automatically into `~/.cache/rustible/zig/` on the first build (about 50 MB,
checksum-verified); a zig already on `PATH`, or one named by
`RUSTIBLE_ZIG`, is used instead. `rustible toolchain install` fetches it ahead
of time. Managed machines need nothing.

Rust targets are installed automatically: Rustible probes your hosts, works
out which architectures are needed, and runs `rustup target add` itself.

To upgrade, see [Upgrading Rustible and a workspace](#upgrading-rustible-and-a-workspace):
the CLI and every workspace that uses it move together.

**Controllers:** Linux x86_64, Linux aarch64, macOS on Apple silicon or Intel.
**Targets:** Linux x86_64 and aarch64, any libc; and macOS, Apple silicon or
Intel, for the operations that make sense there — see §13. Any controller
builds for any target. Not Windows or BSD (the BSD *binary* builds; no
operation knows the platform yet).

## 4. The workspace

A **Rustible workspace** is a Cargo package with a particular shape: your
playbooks, your inventory, and the two generated shims that tie them together.
To create one:

```sh
rustible init infra && cd infra
```

That writes:

```
infra/
├── Cargo.toml         # depends on rustible, rustible-std
├── rustible.toml      # workspace config: which inventory file
├── hosts.kdl          # the machines (§6)
├── build.rs           # generated shim: finds playbooks/. Do not edit.
├── README.md          # yours: says what this is, and links this guide
├── .gitignore         # /target and /.rustible
├── src/
│   ├── main.rs        # generated shim. Do not edit.
│   └── lib.rs         # yours: what more than one playbook needs
└── playbooks/         # one file per playbook
```

Add whatever else you need — it is a normal Cargo package. A `files/`
directory beside `playbooks/` is the usual place for content you
`include_str!` into a playbook; `init` does not create one because it does not
know whether you want it.

Things worth knowing:

- **Adding a playbook is adding a file** under `playbooks/`. `build.rs` scans
  the directory and registers every file carrying `#[rustible::playbook]`.
  Nothing else needs updating.
- **`src/main.rs` and `build.rs` are generated shims.** Do not edit them. If
  they drift after an upgrade, `rustible init --refresh .` rewrites exactly
  those two.
- **`src/lib.rs` is yours**, for what a *second* playbook needs. A function
  taking `&mut Ctx` is the unit of reuse below a collection. Playbooks reach it
  by the package name, so in a workspace named `infra` that is
  `use infra::my_helper;`. It is *not* where a playbook's steps live by
  default — see "Where the code goes" in §7.
- **It is a normal Cargo package.** `cargo add` a dependency, use any crate.
  `cargo clippy` lints playbooks and their helper files too, but in them it does
  not report an unused function, type, field or constant, a file loaded by two
  `mod` lines, or a repeated `#[allow]`.

⚠️ `rustible init` refuses only if one of the files it *generates* is already
there, so running it inside an existing git clone is fine. `README.md`,
`.gitignore` and `playbooks/.gitkeep` are not in that set: the README is
written only when the directory has none and is never overwritten, and
`.gitignore` is appended to. Your own `README.md` and `LICENSE` are left
exactly as they are.

The generated `README.md` exists to answer "what is this directory?" for
whoever opens the repository next — including an agent that has never seen
Rustible. It names the project and links this guide, which is enough to work
from cold. It is yours once written; edit it freely, and `init --refresh`
does not touch it.

### Upgrading Rustible and a workspace

The CLI and the workspace move together, to the same release. Upgrade the CLI:

```sh
cargo install rustible-cli --locked
rustible --version                          # rustible 0.5.0, say
```

Then, in the workspace, move every Rustible crate to that exact version and
check the result before a real run:

```sh
V=$(rustible --version | cut -d' ' -f2)
cargo add rustible@$V rustible-std@$V
cargo add --build rustible-build@$V
cargo add rustible-github@$V                # each collection released with Rustible, if listed
rustible init --refresh .
cargo build
cargo tree -i rustible-sdk                  # exactly one version, $V
rustible playbook run <playbook> --check    # then without --check
```

`cargo add` rewrites an existing pin in place. The rules behind the procedure:

- **The CLI and the workspace must be the same release.** They speak a wire
  protocol to each other, and nothing compares their versions: a release that
  changed the protocol fails with `protocol mismatch` after the build, and
  one that did not is not checked at all.
- **Every crate in the build must use that release's `rustible-sdk`.** Before
  1.0, `"0.5.0"` means 0.5.x only, so a crate left on an older release brings
  a second `rustible-sdk` into the build. The error is a trait bound —
  ``the trait bound `UserKeys: Op` is not satisfied`` — with the versions only
  in a note beneath it. A collection released with Rustible, such as
  `rustible-github`, shares its version; one published separately has its own
  numbers, and needs a release of it that depends on the same `rustible-sdk`.
  `cargo tree -i rustible-sdk` printing one version is the check; when it says
  the name is ambiguous, `cargo tree -i rustible-sdk@<old>` names the crate
  still holding the old one.
- **`cargo update` is not an upgrade.** Before 1.0 it never crosses a minor
  version; it picks up patch releases of the one you pinned.
- **`--refresh` rewrites `build.rs` and `src/main.rs`, nothing else.**
  `Cargo.toml` is yours, so a change to the manifest `rustible init` writes
  reaches you only by hand. To find one, generate a workspace with the new CLI
  and compare; differences in the dependency lines are your own additions,
  anything else is the template's:

  ```sh
  fresh=$(mktemp -d) && rustible init --name <package> "$fresh"
  diff "$fresh/Cargo.toml" Cargo.toml
  ```
- **A release can raise the minimum Rust version.** If cargo says a crate
  requires a newer rustc, run `rustup update`.
- **A release can need a newer version of a dependency than your workspace
  allows.** Cargo then says `failed to select a version for` that crate: lift
  the pin or cap on it in your `Cargo.toml` and run `cargo update`.

A workspace made with `--path-deps` follows the checkout, so there is nothing
to `cargo add`: pull the checkout, reinstall the CLI from it, and refresh, then
build and `--check` as above.

```sh
git -C /path/to/rustible pull
cargo install --path /path/to/rustible/crates/rustible-cli --locked
rustible init --refresh .
```

## 5. The CLI

```sh
rustible init [DIR]                     # create a workspace
rustible playbook list                  # what this workspace holds
rustible playbook create playbooks/x.rs # scaffold one
rustible playbook run <PLAYBOOK>        # build, ship, run
rustible playbook build <PLAYBOOK>      # build for each --target, and stop: no host
rustible inventory show <HOST>          # one host, fully resolved
rustible inventory check                # the inventory, and every playbook's vars
rustible toolchain install              # fetch zig now, not at the first run
rustible fmt                            # format the workspace, playbooks included
```

`<PLAYBOOK>` is either a path (`playbooks/site.rs`) or the name (`site`).
⚠️ That name is the **file** under `playbooks/`, not a group. Examples here
use a playbook called `site` targeting a group called `web`, so the two are
telling apart; if you name them the same, `rustible playbook run web` is still
the playbook.
⚠️ A path is resolved against your **current directory**, not the workspace,
so the name form is safer from a script.

⚠️ Plain `cargo fmt` skips `playbooks/` without saying so. Use `rustible fmt`,
and in CI `rustible fmt --check`, which changes nothing and exits 1 if a file is
unformatted. Both follow your `rustfmt.toml`.

In CI, `rustible playbook build --all --target <TRIPLE>` checks that every
playbook builds for the machines you manage, with no host and no secrets.
Repeat `--target` for each kind of machine; `--help` lists them. With a
playbook instead of `--all`, it prints the path of the binary `playbook run`
would ship, one per target. ⚠️ Every build for a target, `playbook run`'s too,
replaces that same file: copy it before the next one, and never ship what
`--all` leaves there, which holds every playbook.

Useful flags on `playbook run`:

| flag | effect |
|---|---|
| `--check` | change nothing; report what would change (§15) |
| `-v` | show full diffs, facts, a failed command and its stderr, debug lines, and timings |
| `-vv` | show every command the run executes |
| `--limit <HOSTS>` | comma-separated hosts or groups, narrowing the playbook's own `hosts` |
| `--var k=v` | override an inventory var; JSON-looking values parse as JSON |
| `--json` | raw event stream instead of the rendered run |
| `--escalate-password-env VAR` | name of an env var holding the sudo password |

Global flags, valid on either side of the subcommand:

| flag | effect |
|---|---|
| `--workspace <DIR>` | the workspace root; default is to walk up from the cwd |
| `--inventory <FILE>` | use this inventory instead of the workspace's |

Exit codes, which matter if you script this:

| code | meaning |
|---|---|
| `0` | success |
| `1` | refused before touching anything — a bad inventory, a missing var, a build failure |
| `2` | a host failed — **something may have been changed** |
| `3` | the command line, the playbook name, or the hosts it names could not be resolved |

⚠️ `1` and `2` are the important distinction: `1` means the fleet was not
touched, `2` means it is in a state you have to go and look at.

## 6. Describing machines: `hosts.kdl`

Full reference: **[docs/HOSTS_KDL_REFERENCE.md](HOSTS_KDL_REFERENCE.md)**.

The shape:

```kdl
defaults ssh_user="deploy" escalate="sudo"

host "laptop" connection="local"

group "web" {
    vars { nginx_workers 4 }
    host "web1" addr="10.0.1.11"
    host "web2" addr="10.0.1.12"
}

group "db" {
    host "db1" addr="10.0.2.11"
}

group "production" {
    members "web" "db"        // a group of groups
}
```

### Host parameters

Seven, and no others. Set any of them on a `host`, on a `group`, or on
`defaults`; the nearest wins.

| parameter | meaning | default |
|---|---|---|
| `addr` | hostname or address to connect to | none — **required** unless `connection="local"` |
| `connection` | `"ssh"` or `"local"` | `ssh` |
| `ssh_user` | account ssh logs in as | `~/.ssh/config`'s, else your username |
| `port` | ssh port | `~/.ssh/config`'s, else `22` |
| `escalate` | `"sudo"`, `"doas"` or `"none"` | `sudo` |
| `escalate_user` | account to escalate to | `root` |
| `ssh_args` | extra arguments for `ssh` | none |

```kdl
host "db1" addr="10.0.2.50" port=2222 ssh_user="pgadmin"
```

A host can also carry its own `vars` block, which is how one machine overrides
its group:

```kdl
group "web" {
    vars { nginx_workers 4 }
    host "web1" addr="10.0.1.11"
    host "web2" addr="10.0.1.12" {
        vars { nginx_workers 8 }      // this host only
    }
}
```

Numbers are bare (`port=2222`), strings are quoted, booleans are `#true` /
`#false`.

### Things that catch people out

- ⚠️ **There is no implicit `all` group.** `hosts = "all"` fails with
  ``no host or group named `all` `` unless you define one. Ansible's most common
  idiom does not exist here. Either define `group "all" { members ... }` or
  name a real group.
- ⚠️ **`escalate` on a host is a *method*** (`"sudo"`, `"doas"`, `"none"`),
  while `escalate` on a playbook is a **bool**. Same word, two things (§12).
- ⚠️ **`addr` cannot be inherited.** It is host-only; setting it on a group or
  on `defaults` is a load error.
- ⚠️ **`ssh_args` does not merge.** The nearest level that sets it wins whole.
- ⚠️ **`ssh_args` cannot set the login, port or address.** Use `ssh_user`,
  `port` and `addr`; `-l`, `-p`, `-o User=` and the like are a load error.

### SSH, and secrets

There is no `ssh_key` parameter. Rustible shells out to your `ssh`, so it uses
your agent, your `~/.ssh/config` and your known-hosts exactly as a manual
`ssh` would. Anything else goes through `ssh_args`:

```kdl
host "jump" addr="10.0.0.2" {
    ssh_args "-i" "/home/me/.ssh/deploy_ed25519" "-o" "IdentitiesOnly=yes"
}
```

If `ssh user@host` works from your shell, Rustible works.

There is no vault. Keep secrets out of `hosts.kdl` and bring them in at run
time with `ctx.local_secret(path)` (§8).

Every `Secret` and the escalation password are masked in what a run reports,
on the target before it is sent: wherever one appears in an event's text (a
command's stderr, an error, a warning, a diff) or in a panic's message, raw,
JSON-escaped, form- or percent-encoded, or HTML-escaped, it shows as
`<secret>`. A secret you hold as a
plain string is masked once you pass it to `rustible::sdk::mask::register(&s)`.
Text that may hold a secret and that you cut or reshape before it reaches an
event goes through `rustible::sdk::mask::apply_prefix` first, or a secret the
cut halves shows its first part, and one the reshaping rewrites shows as
rewritten.
⚠️ A secret shorter than 4 characters is never masked, and one of 4 to 6
characters only as a whole word. ⚠️ Masking covers what the run reports, not
where the plaintext goes: an argument built with `as_str()` is in the target's
process list, and what your playbook writes to stderr itself is printed as
written.

Validate before running:

```sh
rustible inventory check          # parses, and checks every playbook's vars
rustible inventory show web1      # resolved values, with where each came from
```

## 7. Writing a playbook

The whole skeleton:

```rust
use rustible::prelude::*;
use rustible_std::apt;

#[rustible::playbook(hosts = "web", escalate = true)]
fn main(ctx: &mut Ctx) -> Result<()> {
    ctx.step("nginx installed", apt::Present::new(["nginx"]))?;
    Ok(())
}
```

⚠️ **`authorized_keys` is nested**: it is `rustible_std::ssh::authorized_keys`,
so the import is `use rustible_std::ssh::authorized_keys;`.
`use rustible_std::authorized_keys;` does not compile.

⚠️ **Two import lines, and you need both.** `rustible::prelude::*` gives you
`Ctx`, `Result`, `Facts`, `bail!`, `ensure!` and the `Op` machinery. It does
**not** give you any operations — those come from `rustible_std`, named
module by module. Forgetting the second line is the most common first error.

`#[rustible::playbook]` takes exactly four options:

| option | type | meaning |
|---|---|---|
| `hosts` | string, **required** | a host name or a group name from the inventory |
| `vars` | a type | the `#[rustible::vars]` struct this playbook needs (§11) |
| `escalate` | bool | run every step escalated (§12) |
| `ssh_user` | string | log in as this account instead of the host's `ssh_user`; refused on a `connection="local"` host; escalation runs from this account |

The function signature is fixed:

```rust
fn main(ctx: &mut Ctx) -> Result<()>                  // without vars
fn main(ctx: &mut Ctx, vars: Vars) -> Result<()>      // with vars = Vars
```

⚠️ It is called `main` but it is not a `main`. The macro rewrites it; the
generated `src/main.rs` is the real entry point.

⚠️ **Playbooks cannot call each other.** The build script mounts each one
under a mangled module name (`__pb_nginx_a1b2c3`), and a run compiles only the
playbook you selected, so `crate::other_playbook::helper()` does not compile.
Shared code goes in one of two places, both ordinary Rust:

```rust
use infra::render_config;   // src/lib.rs, by the package name in Cargo.toml
mod helpers;                // a sibling file, declared inside this playbook
```

One playbook per file, and the path under `playbooks/` is the playbook's
name — `playbooks/web/nginx.rs` is the playbook `web/nginx`, which is what
`rustible playbook list` prints and what `run` takes.

### Where the code goes: the playbook, or `src/lib.rs`

**A playbook is the readable record of what happens to a machine**: open it
and read down the page. So steps go in the playbook by default, and
**`src/lib.rs` is earned by a second playbook, and by nothing else.** Moving
code there before a second caller exists buys nothing and costs the reader a
file. A second playbook permits the move, it does not compel it: share the
incidental parts (`ssh_dir`, `caddy_vhost`) and let each play keep the steps
that are its story.

The check for the common mistake: **called once, takes nothing but `ctx`, and
its name restates its body — inline it.** `setup_nginx()` inside a playbook
whose whole purpose is nginx is that; `harden_ssh()` called from four
playbooks is not.

```rust
// Everything inline. The default, and never wrong.
ctx.step("nginx installed", apt::Present::new(["nginx"]))?;
ctx.step("nginx.conf", file::Copy::from_str(CONF).to(NGINX_CONF))?;
ctx.step("nginx enabled", systemd::Enabled::new("nginx").now(true))?;

// Helpers, with the playbook still saying what happens.
ctx.step("base packages", apt::Present::new(["curl", "ufw"]))?;
harden_ssh(ctx)?;                       // in lib.rs: four playbooks call it
ctx.step("firewall enabled", systemd::Enabled::new("ufw").now(true))?;
```

⚠️ The failure to avoid, one extraction at a time:

```rust
use infra::setup_web_server;

#[rustible::playbook(hosts = "web", escalate = true)]
fn main(ctx: &mut Ctx) -> Result<()> {
    setup_web_server(ctx)               // what does this do? another file knows
}
```

**A plain `fn` further down the playbook file is not an extraction.** Use one
to name the phases of a long play, or for a group repeated within it; the
file still reads top to bottom. A long playbook that is merely long gets
`ctx.block(..)` (§8). Bulk private to one playbook — a template, a parser —
goes in a sibling file declared with `mod helpers;` (§7).

**Converting an Ansible repository?** A `roles/` entry used by several
playbooks is a `lib.rs` function; an `include_tasks:` file used once is
inlined into the playbook, in the order it ran. `include_tasks` split YAML
because YAML got long; a Rust file does not have that problem.

| where | what belongs there |
|---|---|
| the playbook | the steps, in order — the default |
| `ctx.block(..)` | grouping steps under one name in the output, and returning a value from them |
| a `fn` lower in the playbook file | naming the phases of a long play, or repeating a group within it |
| `mod helpers;` | bulk private to this one playbook |
| `src/lib.rs` | a **second playbook** needs it |
| a collection crate (§13) | reuse across workspaces or teams |

A plain `fn` is still the unit of reuse. A block groups one place in a
playbook under a name; it is not for sharing code.

## 8. `Ctx`: everything a playbook can do

`ctx` is the single handle. Every method:

```rust
// Run an operation. The only verb. Returns what the op produced (§9).
ctx.step(name: impl Into<String>, op: impl Op) -> Result<Applied<O::Output>>

// Record that a step was deliberately not run. Shows as `skipped`.
ctx.skip(name: impl Into<String>, reason: impl Into<String>)

// Group steps under one name: each prints as `[name] step ... status`.
// The closure returns a Result, so end it with `Ok(..)` and use `?` on the
// block itself. A step belongs to every block open while it runs, whichever
// `Ctx` ran it (an `as_root()` bound earlier included). A block has no result
// of its own: `Block<T>` derefs to what the closure returned, so its fields
// and methods work directly. Return what a later step needs, e.g. the
// `Applied` that matters. The block's own `.completed()`, `.value()` and
// `.into_value()` say whether it was cut short under --check.
ctx.block(name, |ctx| -> Result<T> { ... }) -> Result<Block<T>>

// What this machine is (§10).
ctx.facts() -> &Facts
ctx.host()  -> &HostInfo
ctx.check_mode() -> bool

// Output.
ctx.log(msg)     // a line in the run
ctx.warn(msg)    // a warning, counted in the summary
ctx.debug(msg)   // only with -v

// Escalation, per step (§12).
ctx.as_root()          -> Ctx
ctx.as_user(name: &str) -> Ctx
ctx.as_escalated()     -> Ctx

// Files, between controller and target.
ctx.local_file(path) -> Result<PathBuf>   // upload a controller file, get its remote path
ctx.local_secret(path) -> Result<Secret>  // read into memory, never to disk
ctx.fetch(remote, local_dest) -> Result<()>  // to the workspace; "out/" lands at out/<host>/<file>

// The escape hatch: run something no op covers.
ctx.sys() -> &System
```

⚠️ Both reach a file that lives on the **controller** — the binary runs on the
target and cannot see your disk otherwise — but they differ. `local_file`
uploads it and gives you a path on the target. `local_secret` streams the bytes
into memory and gives you a `Secret`: nothing is written to the target's disk,
it is zeroized on drop, and its `Debug` prints `Secret(<n> bytes)`.

`ctx.fetch` goes the other way. `local_dest` is relative to the workspace
root, and anything outside it is refused. With a trailing `/` the file lands
at `<dest>/<host>/<file>`; without one, every host writes the same path. The
destination is replaced only once the whole file has arrived. Under `--check`
it does nothing (§15).

## 9. Reading what a step returns

`ctx.step(...)` returns `Applied<T>`, where `T` is that operation's output
type. It carries:

| field / method | what |
|---|---|
| `.changed` | `bool` — did this step change anything |
| `.diff` | `Option<Diff>` — what the step planned, `None` if it was already satisfied; for rendering (`.render()`, `.short()`), it cannot be read field by field |
| `.elapsed` | `Duration` |
| `.output() -> Result<&T>` | the output, or an error if unavailable |
| `.into_output() -> Result<T>` | the same, by value |
| `.is_available() -> bool` | whether an output is there to read |

`Applied<T>` also **derefs to `T`**, which is why you can use it directly:

```rust
let account = ctx.step("user", user::Present::new("deploy"))?;
ctx.log(format!("uid {}", account.uid));          // Deref
ctx.step("keys", authorized_keys::Present::for_user(&account).keys([KEY]))?;
```

Under `--check` a step that would change has **no output**: the value only
exists once `apply` has run, and `apply` never runs there. Reading it, by
`Deref` or by `.output()?`, ends the enclosing `ctx.block` with a warning,
and the run goes on after the block; outside any block it ends that host's
dry run the same way. Nothing fails and no guard is needed. Wrap a dependent
group in a block, so a dry run still shows the rest of the playbook:

```rust
let keys = ctx.block("deploy account", |ctx| {
    let account = ctx.step("user", user::Present::new("deploy"))?;
    ctx.step("keys", authorized_keys::Present::for_user(&account).keys([KEY]))
})?;
if keys.changed { /* ... */ }    // the `keys` step's field, through the block
```

```
[web1]  [deploy account] user ................................... would change    exists=yes home=/home/deploy shell=/bin/sh
[web1]    WARNING: [deploy account] not evaluated further under --check: needs the output of step `user`, which would change and so has none
```

`.is_available()` is for branching inside a block instead of ending it.
Reading through a block that was ended this way (`keys.changed` above) is cut
short the same way, so the `if` neither runs nor skips on a guess. At the top
level, as here, that ends the host's dry run with the warning; to keep the
rest visible, put the dependent `if` inside a block of its own.

## 10. Facts

Gathered once per host, before the first step.

```rust
let f = ctx.facts();
if f.has_pm(&Pm::Apt) { ... }
if f.distro == Distro::Alpine { ... }
ensure!(f.is_root, "this playbook needs root");
```

| field | type |
|---|---|
| `os` | `Os` |
| `distro` | `Distro` |
| `distro_version` | `String` |
| `arch` | `Arch` |
| `kernel` | `String` |
| `hostname` | `String` |
| `package_managers` | `BTreeSet<Pm>` — every one found; ask with `f.has_pm(&Pm::Apt)` |
| `init` | `Init` |
| `cpus` | `u32` |
| `memory_mb` | `u64` |
| `user` | `String` — the process's user |
| `is_root` | `bool` |

The enums are `Os`, `Distro`, `Arch`, `Pm`, `Init`, all in the prelude. All
but `Pm` end in an `Other(String)` carrying whatever Rustible read and did not
recognise — a tuple variant, so it is `Distro::Other(_)` in a pattern; `Pm`
has no `Other`, because "no manager Rustible knows" is the empty set. Match
rather than comparing `distro_version` strings, and get the variant names from
the source (see "Finding an operation" below):

```rust
match (&f.os, &f.distro) {
    (Os::Linux, Distro::Debian | Distro::Ubuntu) => { /* apt */ }
    (Os::Linux, Distro::Alpine) => { /* apk */ }
    (Os::Macos, _) => { /* brew */ }
    (os, distro) => bail!("unsupported platform: {} {distro:?}", os.name()),
}
```

**`package_managers` is a set**: every manager whose binary is found (a
Debian box with Homebrew has both `Pm::Apt` and `Pm::Brew`; a mac without
Homebrew has none). On a mac: `Distro::Macos`, `distro_version` from
`SystemVersion.plist`, `Init::Launchd`, and `kernel`/`hostname`/`cpus`/
`memory_mb` from `sysctl`.

**There are no custom facts.** That list is all of them, and there is no
`setup` module or local-facts directory. To answer anything else, ask the
machine yourself through `ctx.sys()`:

```rust
let out = ctx.sys().cmd("findmnt").args(["-no", "FSTYPE", "/"]).run()?;
let root_fs = String::from_utf8_lossy(&out.stdout).trim().to_string();
if root_fs == "btrfs" { /* ... */ }
```

`ctx.sys()` is the same handle operations use — `read_to_string`, `exists`,
`stat`, `cmd`, `write_atomic`, `mkdir_all`. Reach for it to *decide* something;
prefer an operation to *change* something, because `sys` writes have no diff
and no idempotence.

⚠️ **Under `--check`, your own code must not send a request to a network
service, even on `127.0.0.1`**: not with `curl`, `wget` or the service's own
CLI through `ctx.sys()`, an HTTP crate, or `http::Request::send()`. Read it
with an `http::Request` step inside a `ctx.block` (§13, "Calling an HTTP API").

⚠️ **`facts.is_root` is about the process, not the identity a step will run
as.** It is `getuid() == 0`. Under `escalate = true` the whole binary runs
behind `sudo`, so it is true — but under `ctx.as_root()` in an otherwise
unescalated playbook it stays **false**, even though that step will run as
root. To ask whether the work will have privilege, use `ctx.sys().is_root()`,
which accounts for a handle that switched identity. The `user` field has the
same shape: it is the process's user, not necessarily the step's.

## 11. Variables

Declare what a playbook needs; the inventory fills it in.

```rust
#[rustible::vars]
struct Vars {
    /// This doc comment becomes the description in error messages.
    package: String,
    #[default = 4]
    workers: u32,
    #[default = false]
    update_cache: bool,
    #[default = "nginx"]
    service: String,                   // strings too
    optional_note: Option<String>,     // Option = may be absent
}

#[rustible::playbook(hosts = "web", vars = Vars)]
fn main(ctx: &mut Ctx, vars: Vars) -> Result<()> {
    ctx.step("pkg", apt::Present::new([vars.package.as_str()]))?;
    Ok(())
}
```

In `hosts.kdl`:

```kdl
group "web" {
    vars { package "nginx"; workers 8 }
}
```

Rules:

- A field with no `#[default]` and no `Option` is **required**. Every targeted
  host is checked **before anything is built or shipped**, so a missing var
  fails in a second.
- ⚠️ **Vars are flat.** Scalars, lists and enums; there is no nested `vars`
  tree. A map field fails to compile; a struct field compiles and is then
  rejected before the run with `var 'x' is an object; vars are flat scalars,
  lists, or enums`.
- **Precedence, nearest wins:** `--var` on the command line, then the host,
  then the closest group, then outer groups, then the workspace-wide
  `vars { }` block. ⚠️ `defaults` is for **parameters only** — a `vars` block
  inside it is a load error, not a silently ignored one. So a host setting
  `nginx_workers 8` beats its group's `4`, which is the ordinary case.
  `rustible inventory show <host>` prints the winner and where it came from.
- `--var package=htop` overrides the inventory for one run. A value that looks
  like JSON is parsed as JSON.
- `rustible inventory check` validates every playbook against every host it
  targets, without running anything.

## 12. Escalation

⚠️ Four things are called "escalate". They are different.

| where | what it is | example |
|---|---|---|
| playbook attribute | **bool** — escalate every step | `#[rustible::playbook(hosts = "web", escalate = true)]` |
| inventory parameter | **method** — how to escalate | `escalate="sudo"` (or `"doas"`, `"none"`) |
| inventory parameter | **who** to become | `escalate_user="deploy"` (default `root`) |
| `Ctx` method | escalate **one step** | `ctx.as_root().step(...)` |

Per-step escalation, which is what you want when only one thing needs root:

```rust
#[rustible::playbook(hosts = "web")]              // not escalated by default
fn main(ctx: &mut Ctx) -> Result<()> {
    ctx.step("my own scratch file", file::Line::in_path("/tmp/notes")
        .create(true)
        .set("hello"))?;
    ctx.as_root().step("nginx", apt::Present::new(["nginx"]))?;
    Ok(())
}
```

⚠️ An account other than root that a step runs as can read this playbook's
whole binary, including anything `include_str!`'d into it, so keep secrets in
`ctx.local_secret`.

⚠️ A host with `escalate="none"` under a playbook with `escalate = true` runs
**unescalated**. It does not refuse and it does not fail, so a host you
deliberately exempted stays exempt — but you are only told if you ask. The
note is an orchestrator note, which means it appears under `-v` and not in a
default run, and **never under `--json`** (§14). If something automated has to
know, read the host's `escalate` out of the inventory rather than watching the
output for it.

**`escalate = true` needs passwordless `sudo`.** The orchestrator launches the
whole binary behind `sudo -n`, which fails outright if a password is wanted,
before the playbook starts.

`--escalate-password-env` does **not** change that. It supplies a password to
the per-step helper — `ctx.as_root()` and `ctx.as_user()` — inside an
otherwise unescalated playbook:

```sh
RUSTIBLE_SUDO=hunter2 rustible playbook run site --escalate-password-env RUSTIBLE_SUDO
```

The password travels in the start frame, never on a command line, and is
zeroized after use. ⚠️ `doas` cannot take a password this way at all and is
refused; configure it for passwordless use.

## 13. Operations

An operation is one desired state. The naming rule:

- **A type per state, named for the state**: `apt::Present`, `apt::Absent`,
  `systemd::Enabled`, `user::Absent`. There is no `state:` parameter.
- **Things that are genuinely actions get verbs** and always report changed:
  `systemd::Restart`, `systemd::Reload`, `shell::Command`.

### Finding an operation

This guide does not list the operations or their signatures. It would be out
of date the day an operation is added, and a stale signature is worse than no
signature. Three ways to get the real thing, in the order to reach for them:

**1. The source, on your own disk.** `rustible-std` is an ordinary dependency
of your workspace, so cargo has already vendored it:

```sh
ls ~/.cargo/registry/src/*/rustible-std-*/src/        # the modules
grep -n "^pub struct" ~/.cargo/registry/src/*/rustible-std-*/src/systemd.rs
grep -n "pub fn" ~/.cargo/registry/src/*/rustible-std-*/src/apt.rs
```

Every public item is documented with a `///` comment above it, including what
it refuses to do and why. This is the fastest and most reliable route, and it
works offline.

**2. Rendered docs, locally.** From your workspace:

```sh
cargo doc -p rustible-std --no-deps --open
```

**3. [docs.rs/rustible-std](https://docs.rs/rustible-std/latest/rustible_std/)**,
the same thing on the web.

The modules carrying operations are `apt`, `archive`, `brew`, `file`, `group`,
`hostname`, `http`, `shell`, `ssh`, `sysctl`, `systemd` and `user`. What is in
each is a `grep` away; what you cannot get that way — which shape to reach
for, and what bites — is the rest of this section.

### Operations from elsewhere

`rustible-std` is not the only source of operations. A **collection** is an
ordinary crate that depends on `rustible-sdk` and exports operations, so you
add one the way you add any dependency:

```sh
cargo add rustible-github
```

```rust
use rustible_github::github_ssh_keys_to_user;

// fetches flipbit03's public keys from GitHub and puts them in admin's
// authorized_keys, as two visible steps in one block
let keys = github_ssh_keys_to_user(ctx, "flipbit03", "admin")?;
ctx.block("report", |ctx| {
    ctx.log(format!("{} key(s) added", keys.added.len()));
    Ok(())
})?;
```

Under `--check` nothing is fetched, so the helper has no value: reading
`.changed` or `.added` ends the enclosing block, or the host's dry run.
Put the code that depends on it in a block, as above.

`rustible-github` is the worked example of a collection, and small enough to
read end to end if you are writing your own. It also exports
`rustible_github::UserKeys` for the fetch on its own, `GithubSshKeysToUser`
for the configurable form of the helper above, and a `Fetch` trait so the
HTTP call can be faked in tests.

There is no galaxy and no roles path: collections are crates, `cargo add`
finds them, and `cargo` pins the version.

### The two builder shapes

⚠️ Most operations are `::new(...)` and are complete immediately. Operations
that need **two** things — a source and a destination, or a file and its
content — return a builder that finishes by naming the second:

| operation | starts with | finishes with |
|---|---|---|
| `file::Copy` | `from_str` / `from_bytes` / `from_local_path` | `.to(dest)` |
| `http::Download` | `get(url)` | `.to(dest)` |
| `archive::Extracted` | `from_path(src)` | `.to(dest)` |
| `file::Symlink` | `at(link)` | `.pointing_to(target)` |
| `file::Line` | `in_path(file)` | `.set(line)` |
| `file::Block` | `in_path(file)` | `.set(block)` |
| `ssh::authorized_keys::*` | `for_user(&acct)` / `for_user_name(n)` / `for_account(home, uid, gid)` / `in_file(path)` | `.keys([..])` |
| `user::Membership` | `of(&acct)` / `of_name(n)` | `.in_group(&g)` / `.in_group_named(n)` |

⚠️ **The constructor is not always `new`.** `file::Directory`, `file::Absent`
and `file::Attrs` start at `at(path)`; `user::Existing` is `named(..)`. When in
doubt, grep the module rather than guessing:

```sh
grep -n "pub fn" ~/.cargo/registry/src/*/rustible-std-*/src/file/directory.rs
```

⚠️ A finisher turns the builder into the operation, so anything on the
*operation* is chained **after** it — `archive::Extracted::from_path(x).to(d).creates(m)`,
not `.creates(m).to(d)`.

So:

```rust
// complete as written
apt::Present::new(["nginx", "curl"])
systemd::Enabled::new("nginx").now(true)
user::Present::new("deploy").shell("/bin/bash").groups(["docker"])
user::Present::new("deploy").gid("www-data")     // primary group
http::Request::post(URL).bearer(&token).json(&body)

// needs a finisher
file::Copy::from_str(CONF).to("/etc/nginx/nginx.conf").mode(0o644)
http::Download::get(URL).to("/tmp/x").checksum("sha256:...")
file::Line::in_path("/etc/hosts").set("10.0.0.1 db")
```

⚠️ Builder methods **consume `self`**, so chain them. Assigning a half-built
op to a variable and calling a method on it will not compile the way you
expect.

⚠️ **The apt and brew operations take a list where most others take one
name.** `apt::Present::new(["nginx"])`, `brew::Present::new(["nethack"])` —
with the brackets, even for a single package. `apt::Present::new("nginx")`
does not compile. Every other constructor
(`user::Present::new`, `systemd::Enabled::new`, `group::Present::new`,
`hostname::Is::new`) takes a single name, which is exactly why the apt one
catches people.

⚠️ **`file::Copy::from_local_path` reads a path on the *target*, not on your
machine.** "Local" means local to the running playbook, which is the target.
For a file that lives on the controller, either embed it at compile time or
stream it:

```rust
// embedded in the binary
file::Copy::from_bytes(include_bytes!("../files/nginx.conf")).to("/etc/nginx/nginx.conf")

// or uploaded at run time, returning its path on the target
let staged = ctx.local_file("files/nginx.conf")?;
file::Copy::from_local_path(staged).to("/etc/nginx/nginx.conf")
```

⚠️ `file::Copy` copies one regular file to one path: a source that is a
directory is refused, and so is a `dest` that is a directory or a symlink
(remove it with `file::Absent` first).

### A worked example

```rust
use rustible::prelude::*;
use rustible_std::{apt, file, group, systemd, user};

const CONF: &str = include_str!("../files/nginx.conf");

#[rustible::playbook(hosts = "web", escalate = true)]
fn main(ctx: &mut Ctx) -> Result<()> {
    let f = ctx.facts();
    ensure!(f.has_pm(&Pm::Apt), "{} is not apt-based", f.hostname);

    ctx.step("nginx installed", apt::Present::new(["nginx"]))?;

    // The primary group first: `user::Present` resolves `.gid(3000)` against
    // /etc/group and refuses if nothing carries it. See the traps below.
    ctx.step("deploy group", group::Present::new("deploy").gid(3000))?;

    let deploy = ctx.step(
        "deploy user",
        user::Present::new("deploy")
            .uid(3000)
            .gid(3000)
            .shell("/bin/bash")
            .groups(["www-data"]),
    )?;
    ctx.log(format!("deploy is uid {}", deploy.uid));

    let conf = ctx.step(
        "nginx.conf",
        file::Copy::from_str(CONF).to("/etc/nginx/nginx.conf").mode(0o644),
    )?;

    ctx.step("nginx enabled", systemd::Enabled::new("nginx").now(true))?;
    if conf.changed {
        ctx.step("nginx reloaded", systemd::Reload::new("nginx"))?;
    }
    Ok(())
}
```

### Traps worth knowing before you use these

**`file::Line` without `matching` leaves the old line behind.** With only
`.set(..)`, the match is whole-line equality, so it matches the value you are
setting and nothing else. That is idempotent — the second run reports `ok` —
but the line it was supposed to replace is still there, above the new one, and
for a config file read top to bottom the stale one may be the one that wins.
The file gains a line every time the *value* changes, not every time you run.
Give it a regex that matches the **old** value too:

```rust
file::Line::in_path("/etc/ssh/sshd_config")
    .matching(r"^#?\s*PasswordAuthentication\b")
    .set("PasswordAuthentication no")
```

It also refuses a file that is not there — `/etc/x does not exist (use
.create(true) to create it)` — because editing a line in a file you have not
created is more often a typo than an intention. `.create(true)` before `.set`
opts in.

Only the **first** match is rewritten, so a file that already has two such
lines keeps the second. And ⚠️ an invalid regex **panics**; it is not an error
you can catch.

**Prerequisites are refused, never created.** Nothing creates a group, a home
directory's parent, or a destination directory as a side effect. Sequence them:

```rust
ctx.step("docker group", group::Present::new("docker"))?;
ctx.block("app account", |ctx| {
    let app = ctx.step("app user", user::Present::new("app").groups(["docker"]))?;
    ctx.step("keys", authorized_keys::Present::for_user(&app).keys([KEY]))?;
    Ok(())
})?;
```

In a real run most of these refuse in `check`, before anything is touched,
naming the operation you wanted — `user`, `group` and `authorized_keys` all
do. Under `--check` most do not: a prerequisite an earlier step could create
is reported as `would change`, not refused, except an existing account's
missing group and keys for an account that does not exist (§15).
⚠️ `file::Copy` does not check that the destination's directory exists, so a
copy into a directory that does not exist fails at `apply`, after earlier
steps have already changed the machine. Create the directory first.

**`archive::Extracted` re-extracts every run unless you give it `.creates()`.**
Nothing about a directory full of files tells it the archive was already
unpacked, so without a marker it reports `changed` every time — which is
otherwise the signature of a bug. Give it, relative to the destination, the
member the archive lists last (`tar -tf x | tail -1`), or a path a later step
creates once the extraction succeeded. An extraction that fails partway leaves
the members before the failure in place, so a marker the archive lists early
makes the next run `ok` over a partial tree.

```rust
ctx.step("app extracted", archive::Extracted::from_path(TARBALL)
    .to("/opt/app")                // .to() first: it produces the operation
    .creates("bin/app")            // the member `tar -tf` lists last
    .owner(svc.uid, svc.gid))?;
```

⚠️ Note the order. `.to()` is the finisher that turns the builder into the
operation, and `.creates()` and `.owner()` are on the operation, so they come
**after** it. The same is true of `http::Download`.

⚠️ **Set ownership on the extraction, not only on the directory.** `.owner()`
on `Extracted` chowns **every extracted file and directory**. Creating
`/opt/app` owned by a service account and then extracting into it as root
leaves a correctly-owned directory full of root-owned files, and the run
reports `ok` for the directory step while it happens.

A tarball with pax sparse members (GNU tar `-S --format=posix`, macOS `tar` on
a sparse file) is refused at `check`; the error says how to recreate it.

**A new unit file is invisible until systemd re-reads.** Writing
`/etc/systemd/system/x.service` and then `systemd::Enabled::new("x")` fails
with `not found`. Put a `systemd::DaemonReload::new()` between them.

**`.user(true)` on a `systemd` op manages the units of the account the step
runs as**, so under `escalate = true` that is root's. Chain it on
`ctx.as_user("svc")`. The account needs a login session or linger
(`loginctl enable-linger svc`).

**`owner` takes numeric ids**, never names: `.owner(uid: u32, gid: u32)`. Read
them off a `user::Account` returned by an earlier step. Changing the owner
clears setuid, and setgid with group execute, as `chown` does: give `.mode(..)`
too to keep them.

**`user::Present` has two different group settings.** `.gid(..)` is the
**primary** group and takes a gid, a group name, or a `group::Group` from an
earlier step. `.groups([..])` is the **supplementary** list, and `.append(bool)`
says whether it adds to the current set or replaces it. Both require the groups
to exist already.

**`apt` and `brew` are the only package managers with operations.**
`Pm::Dnf`, `Pm::Apk` and the rest exist as *facts* with nothing behind them,
so guard — with `has_pm`, since a host can have several:

```rust
ensure!(f.has_pm(&Pm::Apt), "{} has {:?}", f.hostname, f.package_managers);
```

An apt step that would install, upgrade or remove a held package it names
(`apt-mark hold`) fails, under `--check` too: `apt-mark unhold` it first.

**`brew` refuses root** (Homebrew does), so a playbook with `escalate = true`
cannot use `brew::Present`/`Absent` directly: run it unescalated or use
`ctx.as_user(..)`. Like `apt`, it takes a list: `brew::Present::new(["x"])`.
It gates on `Pm::Brew` being found, not on the OS, so Linuxbrew works.
`brew::Absent` refuses a pinned formula, under `--check` too: `brew unpin` it
first. `brew::Absent` removes only the formulae it names, and `brew::Present`
removes none: orphaned dependencies stay, so add a step running
`brew autoremove` if you want them gone. Name the formula, not an alias or old
name (`python3`): one brew did not link at `<prefix>/opt/<name>` makes
`Present` report `changed` every run and `Absent` report `ok` with the formula
still installed.

**Every operation declares where it runs and refuses the rest by name.** On a
mac, `user::*` except `user::Existing`, `group::*`, `hostname::Is`,
`sysctl::Present`, `apt::*` and `systemd::*` refuse (there `/etc/passwd` lists
only system accounts and there is no `/proc`); `file::*`, `shell`, `http`,
`archive` and `brew` run. `user::Existing` and `ssh::authorized_keys`'
`for_user_name(..)` look the account up in Open Directory there; an account's
`groups` are the groups whose `GroupMembership` lists it, fewer than `id -Gn`
prints. A platform Rustible does not know is refused by every op.

⚠️ **Take an account's home from Rustible; never write `/home/<name>`.** A
mac keeps homes under `/Users`, and any account's home can be elsewhere.
`user::Existing::named(n)`, or the `Account` that `user::Present` returns,
carries it as `.home`, a `PathBuf`: join onto it, and pass it to a template
as is.

```rust
let home = ctx.step("syncthing account", user::Existing::named("syncthing"))?.into_output()?.home;
let conf = template!(include_str!("../files/app.conf.j2"), home = &home)?; // data = {{ home }}/data
ctx.step("app.conf", file::Copy::from_str(&conf).to(home.join(".config/app/app.conf")))?;
```

`user::Existing` only reads, so its output is there under `--check` too; a
`user::Present` that would create the account has none (§9).

**`ctx.as_root()` returns a `Ctx` by value**, and `step` takes `&mut self`.
Chain on the temporary, or bind it `mut`:

```rust
ctx.as_root().step("x", op)?;           // fine
let mut root = ctx.as_root();           // also fine
let root = ctx.as_root(); root.step(..) // E0596: cannot borrow as mutable
```

### Templates: `template!`

`template!` renders Jinja2 (minijinja) to a `String`, on the target. It is a
value, not an operation: the text goes into any op — `file::Copy`,
`file::Line`, `file::Block`, a command's stdin, a request body — which diffs
and dry-runs it as usual. It is in the prelude.

```rust
#[derive(rustible::serde::Serialize)]
#[serde(crate = "rustible::serde")] // or `serde::Serialize` with serde in your workspace
struct Vhost { host: String, upstream: String }

let vhosts = vec![
    Vhost { host: "a.example.com".into(), upstream: "127.0.0.1:8080".into() },
    Vhost { host: "b.example.com".into(), upstream: "127.0.0.1:9000".into() },
];
let conf = template!(
    include_str!("../files/Caddyfile.j2"),   // relative to this file
    email = "admin@example.com",
    vhosts = &vhosts,                      // anything `Serialize`, borrowed
)?;
ctx.step("Caddyfile", file::Copy::from_str(&conf).to("/etc/caddy/Caddyfile"))?;

// Ad hoc nested data, no struct needed
let ops = [
    rustible::json!({ "name": "alice", "level": 4 }),
    rustible::json!({ "name": "bob",   "level": 2 }),
];
let ops_txt = template!(
    "{% for op in ops %}{{ op.name }} (level {{ op.level }})\n{% endfor %}",
    ops = &ops,
)?;
// alice (level 4)
// bob (level 2)
```

- **The template** is a string literal, `include_str!("x.j2")`, or any
  `&str` known only at run time (a *dynamic* template). Name a templated file
  for what it renders plus `.j2` (`Caddyfile.j2`, `script.sh.j2`); a plain
  file copied with `file::Copy::from_str(include_str!(..))` is never
  templated, `{{ }}` and all.
- **Variables**: `name = value`, any name (`type = ..` too), and at most one
  `..map` (a struct, a map, a `rustible::json!({..})`) for names known only at
  run time; a named argument wins over the map's key. `rustible::json!` builds
  nested data without a type.
- **Checked when the playbook compiles** (literal and `include_str!`): the
  syntax of every file in the tree, every target of `include`/`extends`/
  `import` exists, every name the top-level template reads is passed
  (unless there is a `..map`; a name it `set`s itself is not required), and
  every name passed is read somewhere. **Checked when it renders**, on the
  target, where the macro is called: names in included files, nested fields
  (`{{ v.upstrem }}`), and all of a dynamic template. The error names the
  file and line; `?` returns it before the step that would write runs.
  `--check` renders every template it reaches (not one fed from a
  would-change step's output: §9). rust-analyzer shows the compile-time
  errors too, but after an edit to only a template file it shows the old
  result until the playbook's `.rs` changes or rust-analyzer restarts.
- **Strict undefined**: a missing name or field that is printed, looped
  over, compared or tested for truth (`{% if %}`) is an error, never empty
  text. ⚠️ Handed to a filter or an `is` test first, it passes silently:
  `v.itmes | join(",")` renders `""`, `selectattr("admn")` keeps nobody,
  `v.nope is none` is false. Every top-level name is passed, so an optional value is an `Option`: `None` renders `None`,
  `{% if x %}` is false for it, and `x | default("off", true)` replaces it.
  `is defined` and `default(..)` are for names that may be absent: a
  spread's, an included file's.
- ⚠️ **`true` renders as `True`**, `None` as `None`, a list as `['a', 'b']`:
  Jinja's Python spellings. Use `| lower` or `| tojson` where a config file
  wants `true` or JSON.
- **Whitespace**: `trim_blocks` is on (the newline after a `{% %}` tag
  goes), `lstrip_blocks` off (indentation before a tag stays); a template's
  and an included file's final newline stays, so `{% include "x.j2" %}` on
  its own line renders the file's lines; `{%-`/`-%}` strip by hand; nothing
  is autoescaped.
- **Includes** (`include`, `extends`, `import`, `from … import`) resolve
  relative to the file that contains them; a literal's, relative to the
  playbook. The target must be a string literal (or a list of them, or
  `"a" if x else "b"`). Every reached file is embedded in the binary, and
  editing one rebuilds the playbook. A dynamic
  template can include nothing: read target-side files in Rust
  (`ctx.sys().read_to_string`) and pass them in.
- In a child that `extends`, only `{% block %}` contents are output. An
  included file's `{% set %}` outside a loop changes the includer's
  variable (Jinja2's does not).
- A `Secret` renders as its plaintext; the run masks it in what it reports
  as it masks any secret (§6), through `tojson`, `urlencode` and `escape`
  too, but not reshaped otherwise (`indent`, `upper`).
- **Filters, tests, functions**: every minijinja built-in (listed in
  `template!`'s rustdoc). Ansible's own (`to_nice_json`, `regex_replace`, …)
  are not there: compute in Rust, render in the template.

### Calling an HTTP API

`http::Request` is Ansible's `uri`: `Request::get(url)`, `post`, `put`,
`patch`, `delete`, `head`, or `Request::method("OPTIONS", url)`. A `GET`,
`HEAD` or `OPTIONS` reports `ok`; any other method reports `changed` unless
`.changed_when(|resp| ..)` decides. Any `2xx` is success unless `.status([..])`
lists the codes. Read the response into a struct with `json_as`;
`rustible_std::http` re-exports `json!` and `Value` for the untyped case.
Credentials go in as a `Secret` — `.header_secret(name, &s)`, `.bearer(&s)`,
`.basic_auth(user, &s)`. The diff never shows them, and they are masked like
any secret (§6), as is a URL's `user:pass@` password.

Neither `http::Request` nor `http::Download` limits a response's size unless
`.max_bytes(n)` sets one. `Request` holds the body in memory; `Download`
streams it to disk, so fetch large files with `Download`.

⚠️ `Download`'s `.timeout` bounds connecting, the response head and each
wait for more of the body, so a slow download that keeps arriving is never
cut; `Request`'s bounds the whole exchange. `Download` writes only a `200`
response, and fails on any other status, `204` and `206` included.

⚠️ A `.json(..)` body is not a secret: the diff shows it (`-v`, `--json`),
and a server that echoes it into an error puts it in the step's error. To
send a secret in a JSON body, build the JSON yourself and send it with
`.body_secret(&s).content_type("application/json")`.

The structs need serde in your workspace: `cargo add serde --features derive`.

```rust
use rustible::prelude::*;
use rustible_std::{http, user};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Folder {
    #[serde(rename = "type")] // `type` is a Rust keyword
    kind: String,
}

#[derive(Serialize)]
struct FolderType {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Deserialize)]
struct RestartRequired {
    #[serde(rename = "requiresRestart")]
    requires_restart: bool,
}

const API: &str = "http://127.0.0.1:8384/rest";

#[rustible::playbook(hosts = "nas", escalate = true)]
fn main(ctx: &mut Ctx) -> Result<()> {
    // The API key, read on the target into a Secret: never printed.
    let home = ctx.step("syncthing account", user::Existing::named("syncthing"))?.into_output()?.home;
    let config = ctx.sys().read_to_string(home.join(".local/state/syncthing/config.xml"))?;
    let key = config
        .split("<apikey>")
        .nth(1)
        .and_then(|rest| rest.split("</apikey>").next())
        .context("no <apikey> in Syncthing's config.xml")?;
    let key = Secret::new(key);
    let api = |r: http::Request| r.header_secret("X-API-Key", &key);

    let folder = format!("{API}/config/folders/dcim");
    let patched = ctx.block("DCIM is receive-only", |ctx| {
        let got = ctx.step("Read folder", api(http::Request::get(&folder)))?;
        if got.json_as::<Folder>()?.kind == "receiveonly" {
            return Ok(false);
        }
        let set = api(http::Request::patch(&folder)).json(&FolderType { kind: "receiveonly" });
        Ok(ctx.step("Set receive-only", set)?.changed)
    })?;
    // Syncthing applies a config change live and says when it needs a
    // restart: GET /rest/config/restart-required, POST /rest/system/restart
    // (docs.syncthing.net/rest/config.html, /rest/system-restart-post.html).
    // In a block of its own, so a dry run carries on past it (see below).
    ctx.block("Syncthing restarted if it must be", |ctx| {
        if *patched {
            let asked = api(http::Request::get(format!("{API}/config/restart-required")));
            if ctx.step("Restart required?", asked)?.json_as::<RestartRequired>()?.requires_restart {
                ctx.step("Restart", api(http::Request::post(format!("{API}/system/restart"))))?;
            }
        }
        Ok(())
    })?;
    Ok(())
}
```

⚠️ **Nothing is sent under `--check`**, not even a `GET`: the step reports
`would change` with no output, so reading the response ends the enclosing
block with a warning (§15). Above, the dry run stops seeing at the first
`json_as`, and the second block, which reads the first block's value, ends
too.

### When no operation fits

`shell::Command` runs something Rustible has no operation for:

```rust
// a program and its arguments -- no shell, no word splitting, no globbing
ctx.step("regenerate", shell::Command::new("update-initramfs").arg("-u"))?;

// when you genuinely need a shell
ctx.step("pipeline", shell::Command::sh("apt-get update && apt-get upgrade -y"))?;
```

⚠️ `new` takes a **program name**, not a command line.
`shell::Command::new("apt-get update")` tries to execute a binary with a space
in its name. `sh(script)` is `new("/bin/sh").args(["-c", script])`.

**Making it idempotent.** On its own a command reports `changed` every run,
because Rustible cannot know what it did. Three builders fix that, and the
first two are Ansible's by the same names:

| builder | behaviour |
|---|---|
| `.creates(path)` | skip, reporting `ok`, if `path` **exists** |
| `.removes(path)` | skip, reporting `ok`, if `path` **does not exist** |
| `.changed_when(\|out\| ...)` | run, then decide from the output whether it counted as a change |

```rust
// runs once; afterwards the marker exists and the step reports ok
ctx.step("bootstrap the database",
    shell::Command::sh("initdb -D /var/lib/pg").creates("/var/lib/pg/PG_VERSION"))?;

// only tears down when there is something to tear down
ctx.step("drop the socket",
    shell::Command::new("rm").arg("/run/app.sock").removes("/run/app.sock"))?;

// runs every time, but only counts as changed when it did something
ctx.step("sync",
    shell::Command::new("rsync").args(["-a", "src/", "dst/"])
        .changed_when(|out| !out.stdout.is_empty()))?;
```

⚠️ `.changed_when` still **runs** the command — there is no other way to know
what it would do — so it makes the report honest, not the command safe. Use
`.creates` / `.removes` when you want the command skipped entirely. And in
check mode a `changed_when` step reports `would change` either way, because
the command does not run there.

Other useful builders: `.cwd(dir)` (Ansible's `chdir`), `.env(k, v)`,
`.stdin(bytes)`.

Prefer a real operation where one exists: `shell::Command`'s diff is only the
command line, not a before and after, and `.creates` is a marker rather than
a description of the state you wanted.

## 14. Running, and reading the output

```sh
rustible playbook run site
```

Each step is a line:

```
[web1]  nginx installed ......................................... changed         nginx=1.24.0-2
[web1]  deploy user ............................................. ok
[web1]  nginx.conf .............................................. changed         +3 -1 lines
```

`-v` adds diffs, facts, and a failed command's stderr, caught or not. `-vv`
adds every command executed. Control characters other than a newline or
tab, and invisible formatting characters, print escaped (`\u{1b}`, `\r`);
`--json` carries them as they are.

Every run ends with one row per host:

```
host   ok  changed  would change  skipped  failed  recovered  warnings
web1    3        2             0        0       0          0         0
web2    3        2             0        0       0          0         0
```

A host that never got as far as running gets a `failed: <reason>` row instead
— a connect error, a build failure. `recovered` counts failures the playbook
caught; see "When a step fails" below.

**Read the `changed` column on a second run.** An operation that reports
`changed` every time is not idempotent, and that is a bug worth reporting.

`--json` emits the raw event stream, one JSON object per line, for scripting.

### What a run costs

The first run for a given architecture compiles the playbook into a
self-contained binary, which is the slow part and the only slow part. After
that the binary is cached by source hash: it is rebuilt only when the source
changes, and re-uploaded only when the target does not already have that
exact binary, so a run that changes nothing is dominated by the SSH round
trip rather than by cargo. Adding a second architecture adds one more build,
not one more per-run cost. `-v` prints the run's own timings — trust those
over any number here, since the build is your controller's CPU and nobody
else's.

### When a step fails

`ctx.step(...)?` propagates, so by default the first failure stops that host
and the host is `failed`. A failure the playbook catches does not fail the
host: the step still prints `FAILED` with its error, and the summary counts it
under `recovered` — a step failed, and the playbook caught the error and
carried on.

```rust
// Optional: carry on without it.
if let Err(e) = ctx.step("optional thing", op) {
    ctx.warn(format!("skipping: {e:#}")); // {e:#}: the whole chain; {e} names only the step
}

// Retry: a loop. Failed attempts print FAILED; the attempt that succeeds
// prints its status, and the recap shows the failures as recovered.
// `.timeout` bounds each attempt (30 seconds by default).
let mut attempts = 0;
while let Err(e) = ctx.step(
    "wait for the api",
    http::Request::get("http://127.0.0.1:8080/health")
        .timeout(std::time::Duration::from_secs(5)),
) {
    attempts += 1;
    if attempts == 5 {
        return Err(e); // gives up: this attempt is `failed`, the four before it `recovered`
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
}
```

⚠️ A cancelled run (ctrl-c) and a panic always fail the host, even when the
playbook catches the error.

⚠️ To add words to a step's error, wrap it: `.context("…")`. `bail!("…{e}")`
or `Error::msg(..)` makes a new error, so the step it came from counts as
`recovered` while the host still fails.

⚠️ `.unwrap()` or `.expect(..)` on a step's error panics, and the step then
counts as `recovered` while the host fails. Use `?`, which names the step as
the failure.

**Hosts run in parallel, and one failing does not stop the others.** Every
host runs to completion; the summary says which failed, and the process exits
`2`. There is no `serial:` or `any_errors_fatal:` — to roll a change out in
batches, use `--limit` and run it more than once.

⚠️ A `--limit` that selects nothing is an error, not an empty success, so a
typo cannot look like a clean no-op deploy.

**To see which machines a playbook would touch** before touching them, read
its `hosts` attribute and resolve that name against the inventory:

```sh
rustible inventory show web1    # one host, resolved, with the source of each value
```

`rustible inventory check` reports counts (`ok (4 hosts, 3 groups)`) rather
than a listing, so it tells you the file is sound, not who is in it.

`--check` also tells you, but it builds and connects first.

`--json` writes one object per line, each wrapping something in a `host` key:
protocol frames arrive as `{"host":..,"frame":{"Event":{"StepStarted":{..}}}}`,
and the orchestrator's own lines use `error`, `stderr`, `exit` or `fetched`
instead. Events are nested under `frame.Event.<Variant>`.

The two views differ in both directions. The stream carries step detail the
renderer summarises — and the renderer carries the orchestrator's **notes**,
which the stream has no member for at all: the binary upload, and the
`escalate="none"` note from §12. A script watching `--json` does not see them.
Read one run with `rustible playbook run x --json | head` before writing
against it.

## 15. Check mode

```sh
rustible playbook run site --check
```

Nothing is modified. Steps report `would change` instead of `changed`, with
the diff they would have applied.

Under `--check`:

- ⚠️ **A step that would change has no output.** Its value only exists once
  `apply` has run, and `apply` never runs here. Reading it ends the
  enclosing `ctx.block`, or outside any block that host's dry run, with
  `WARNING: [block] not evaluated further under --check: …`, and the run
  carries on after the block (§9). Nothing failed: the dry run could not see
  further. Keep a dependent group in a block so the rest stays visible.
- **A prerequisite an earlier step could create is not refused.** A new
  `user::Present` whose group is not there yet, a `systemd::Enabled` for a
  unit no package has installed yet, a `file::Line` in a file nothing has
  written yet: each reports `would change`; its diff shows the state it would
  set, or says what it is waiting for. If the earlier step is actually
  missing from the playbook, the **real** run refuses at that step, before
  that step touches anything but after the steps before it have run — so a
  dry run does not catch a forgotten `group::Present`; the real run does, and
  stops there. Two things are refused under `--check` anyway: an
  **existing** account's missing group, and `authorized_keys` for an account
  that does not exist yet (chain from the `user::Present` step with
  `for_user(&account)`, or dry-run again once the account exists). Refusals
  about the machine itself (not root, wrong platform, a masked unit, no
  `usermod` on BusyBox, a sysctl key this kernel lacks) hold in both modes.
- **A step under `ctx.as_user(name)` waits for an account that does not
  exist yet:** `would change`, ``waits for account `name` ``. A direct
  `ctx.as_user(name).sys()` call still fails.
- **Nothing outside the target is contacted, nor a network service on it**,
  and your own code is bound too (§10). A step whose answer is remote,
  such as `http::Request` (any method) or `rustible_github::UserKeys`,
  reports `would change` with no output.
  `apt::Latest::update_cache(..)` does not refresh under `--check`: if the
  lists are older than the age you gave (with `Duration::ZERO`, always), the
  step reports `would change` with "candidate versions unknown"; a real run
  refreshes and decides.
- **`ctx.fetch` does nothing.** It logs what it would fetch, and to where.

**`.changed` is `true` in check mode** when the step would have changed
something. So `if conf.changed { ... reload ... }` fires under `--check` too,
and the reload appears as its own `would change` line. The dry run shows you
the whole shape of the real run, conditionals included.

## 16. When something goes wrong

| symptom | cause |
|---|---|
| ``no host or group named `all` `` | there is no implicit `all` group (§6); exits 3 |
| `cannot find module or crate 'apt' in this scope` | missing `use rustible_std::apt;` (§7) |
| `not evaluated further under --check` | a read of a would-change step's output; the dry run did not evaluate the rest of that block (§9, §15) |
| a step printed `FAILED`, yet the host is not failed | the playbook caught the error; the summary counts it under `recovered` (§14) |
| `var X is not declared by this playbook` | the inventory sets a var the playbook's `Vars` does not declare; harmless, but usually a typo |
| ``missing required var `x` `` | a `Vars` field with no `#[default]` and no value in the inventory |
| `sudo: a password is required` | `escalate = true` needs passwordless sudo; the flag does not help there (§12) |
| `curl is missing and is needed to download zig …` | install `curl`, or set `RUSTIBLE_ZIG` to a zig already on the machine (§3) |
| a host is absent from the run | the playbook's `hosts` does not match it; check `rustible inventory show <host>` |

Useful first moves:

```sh
rustible inventory check                 # inventory + every playbook's vars
rustible inventory show web1             # what web1 resolves to, and from where
rustible playbook run site --check -v    # what would change, with diffs
rustible playbook run site -vv           # every command executed
```

## 17. Writing your own operation

If `rustible-std` has no operation for something, you have three options, in
increasing order of effort:

1. **`shell::Command`** — fine for a one-off, never idempotent.
2. **A helper function** that composes existing operations. It lives in the
   playbook that uses it, and moves to `src/lib.rs` once a *second* playbook
   needs it (§7). Note the parameters: a helper worth having is one the caller
   configures.
   ```rust
   pub fn nginx_site(ctx: &mut Ctx, name: &str, conf: &str) -> Result<()> {
       ctx.step(format!("{name} config"), file::Copy::from_str(conf)
           .to(format!("/etc/nginx/sites-enabled/{name}")))?;
       Ok(())
   }
   ```
3. **A real operation**, which is a type implementing `Op`. That is two
   methods and an intent type: `check` decides what would change and returns
   it as the op's own typed intent, `apply` executes that intent, and the
   step's diff is rendered from it by the intent's `diff()`. The intent never
   wraps a `Diff`: `apply` must not take its instruction from the report.
   Everything it does to the machine goes through the `System` handle it is
   given, which is what makes it testable.

A collection is an ordinary crate that depends on `rustible-sdk` and exports
operations; `cargo add` it and use it, as in "Operations from elsewhere"
above. `rustible-github` is the worked example to copy the shape from; its
lookup's intent is `Infallible`, so for an op with a real intent see
`rustible_std::sysctl`.

Its tests reach the test API, among it the `Fake` backend, `System::fake`,
`event::Collect`, `testing::ctx` and `testing::dry`, and
`#[rustible::integration_test]`, through the `testing` feature. Enable it in
`[dev-dependencies]` only, at the same version as the normal dependency, so
nothing a playbook builds contains it. `X.Y.Z` is the release your workspace
uses, `$V` in "Upgrading Rustible and a workspace":

```toml
[dependencies]
rustible-sdk = "X.Y.Z"

[dev-dependencies]
rustible-sdk = { version = "X.Y.Z", features = ["testing"] }
rustible = { version = "X.Y.Z", features = ["testing"] }  # only for #[rustible::integration_test]
```

Without it the compiler reports the name as unresolved, ``no `Fake` in
`backend` `` for one, with the note `found an item that was configured out`. A test builds its `Ctx` with
`testing::ctx(sys)`, and sees what `--check` reports through
`testing::dry(&ctx)`, a twin whose steps count in the same run.

To contribute an operation to `rustible-std` itself, read
[`CLAUDE.md`](../CLAUDE.md) — it covers the shape, where the tests go, and the
traps that make a test pass while proving nothing.

---

## Where else to look

| | |
|---|---|
| [docs.rs/rustible-std](https://docs.rs/rustible-std/latest/rustible_std/) | every operation's exact signature |
| [docs.rs/rustible-sdk](https://docs.rs/rustible-sdk/latest/rustible_sdk/) | `Ctx`, `System`, `Op`, facts |
| [docs/HOSTS_KDL_REFERENCE.md](HOSTS_KDL_REFERENCE.md) | the inventory format in full |
| [docs/01_VISION.md](01_VISION.md) | why it is built this way |
| [CLAUDE.md](../CLAUDE.md) | contributing to Rustible itself |
