# Rustible

An independent replacement for Ansible. A playbook is an ordinary Rust file
with typed operations and typed outputs. Running one compiles it into one
self-contained binary per target — static musl on Linux, a Mach-O linked only
against `libSystem` on macOS — ships it over SSH, runs it *there*, and
streams `changed / ok / failed` back with dry run and diffs. The target needs
nothing installed: no Python, no agent, no runtime.

Read this file first, then `docs/01_VISION.md` for whatever you are about to
touch. This file says how to work here; the vision doc says what the thing is
and why. The rest are read when you need them:

| | |
|---|---|
| `docs/06_BUILD_PLAN.md` §4 | the checklist of what an operation ships |
| `docs/USING_RUSTIBLE.md` | operating Rustible as a *user*: what we hand external adopters |
| `docs/HOSTS_KDL_REFERENCE.md` | describing machines: parameters, vars, groups |
| `docs/DEVELOPING.md` | setting up the machines the machine tier needs |
| `docs/plan/DECISIONS.md` | every decision, each with how to reverse it |
| `docs/plan/PROGRESS.md` | the resume point |

## The contract

**`docs/01_VISION.md` is the source of truth on intent.** It is long and it is
vetted. On intent, guarantees, decisions with their reasons, and the concepts
a playbook author works with (one type per desired state, one verb, typed
outputs), when code and vision disagree the vision wins and the code is wrong,
unless the author decides otherwise in the session you are in. On types,
fields, signatures and how a guarantee is implemented, the source is the
authority. When you cannot tell which of the two a disagreement is, treat it
as intent and raise it.

**The vision contains no code.** No code blocks of any kind: not a type, a
trait or a signature, not an example playbook or inventory, not a CLI session
or rendered output. Each goes stale on the next change, and something else is
already the authority on it. Instead the vision says in prose what a thing is
and what must hold, and points at where the real one lives: the source for a
definition ("the `Op` trait in `crates/rustible-sdk/src/op.rs`"), and for a
playbook, an inventory or a run, the compiled examples in
`examples/workspace`, which CI builds and which therefore cannot drift. Names
stay inline (a type, an op, a flag, a path), because a name is a pointer, not
a snippet. Prose that restates code in words (field by field, step by step,
variant by variant) is code by another name: state the idea and point at the
source. Prose goes stale too, so the same test applies to it: if a line would
go stale when a field is added or an op's internals change, it does not belong
there, which rules out one op's internals (the flags it passes, the files it
reads) and any "what is in the tree" status. What the vision does carry: a
design decision with its rationale and the alternatives it beat, including
when the decision is a tool, a library or a mechanism (zig and `ring` in 5.3,
KDL in 10.2, `anyhow` in 14, the `selected` feature in 9), and the
measurements that settled it (5.3's binary sizes); and a short marker that a
stated goal is not yet true (pointing at its `KNOWN GAP` entry) or that a
shape is reserved and not built, so that a promise is never read as a fact.
That marker stays one sentence; it never grows into a status ledger. A
proposed amendment that would only update a struct, a field or a signature is
not an amendment: drop it. Status belongs in `docs/plan/PROGRESS.md`; history,
and the reasons behind implementation choices the vision does not make, in
`docs/plan/DECISIONS.md`.

**Do not edit it on your own initiative.** The rule exists so the contract is
not rewritten by whoever happens to be passing. If your work requires an
amendment, write the exact replacement prose in your report and hand it over.
When the author decides the amendment in the session, applying it is normal.

`docs/plan/DECISIONS.md` is the running log of every decision made while
building, each with a `Reverse:` clause saying how to undo it. Add to it, do
not rewrite it. Entries tagged `PROPOSED AMENDMENT` are open questions;
`KNOWN GAP` and `RECOMMENDED` are things deliberately left undone.

`docs/plan/PROGRESS.md` is the resume point. Keep it true: a stale line there
sends the next session hunting for work that is already done, or repeating it.

## The dependency rule

**rustup, a C compiler, and `curl` is the entire set of dependencies on the
controller, and that must never grow.** Not a preference, not a default to be
revisited: it is the property the project exists to have. Target hosts need
nothing at all, ever. zig is not on that list because `rustible` fetches it
itself; the C compiler is not `rustible`'s but cargo's, for a workspace under
`cargo check`, `cargo test` or rust-analyzer, as in any Rust project with a C
dependency.

zig is the C toolchain: `ring` (TLS) compiles a little C, and zig compiles
and links it for every target, carrying its own libc for each, so there is no
compiler to choose, no headers to vendor and no SDK to obtain. `rustible`
fetches the pinned release into `~/.cache/rustible/zig/<version>/` on first
use with the machine's `curl`, verified against a SHA-256 in
`crates/rustible-cli/src/zig.rs`; a zig on `PATH` or named by `RUSTIBLE_ZIG`
wins. `cargo-zigbuild` is a library dependency, not a program anyone installs.
The CLI links no TLS of its own, so `cargo install rustible-cli` needs no C
compiler.

The operator does not type `rustup target add` either — `Cargo::build`
calls `toolchain::ensure_targets_installed` first, because Rustible already
knows which triples the build needs: it has probed the hosts, or `playbook
build --target` named them.

This is what Ansible lost. Its modules need a Python interpreter on every
target, and anything interesting needs more Python on top, so managing Docker
or a cloud API turns into a dependency negotiation with every machine you own.
Rustible ships one static binary and asks the target for nothing. Every
addition to what a user must install moves us back toward that, and hurts
adoption more than any feature repays.

So: a crate that bundles a C *library* (`openssl-sys`, `libgit2-sys`) is
unsupported, and the fix is the pure-Rust alternative. No cross-gcc, no
docker for builds, no SDK copied off another machine. If a change appears to
require another tool, that is a design problem to solve, not a requirement to
document. `docs/plan/M8.md` is how this rule came to name zig.

## Other rules

- **`escalate`, never `become`.** `become` is a reserved Rust keyword and the
  name is gone everywhere: the attribute, the inventory, the CLI, the code.
- **Never run `cargo publish` by hand.** Releases are cut by tagging and
  publishing a GitHub release, which fires `.github/workflows/release.yml`;
  that workflow is the only thing that publishes to crates.io.
- **The tree's version is `0.0.0` and stays there.** Nobody can publish that,
  so it means exactly "built from source, not released". `release.yml` rewrites
  it from the tag at publish time and fails if any occurrence is missed, so a
  version bump is a tag, never a commit. `rustible init` warns when a binary
  still reporting `0.0.0` is about to write a workspace that depends on it.
- **Release names are exactly `vX.Y.Z`.** No description, no suffix, no
  "v0.1.0 — the streaming release". The tag and the release title are the
  version and nothing else.
- **This repository is communal: it names no personal machine.** Not the
  employer's, not your own, and not under a pseudonym — a renamed host still
  points at hardware nobody else can reach. A tracked inventory names hosts
  that cannot resolve (RFC 5737 / RFC 1918 documentation addresses), and the
  suite enforces it: `example_workspace_inventory_loads` fails if a host in
  `examples/workspace/hosts.kdl` gains a routable address. Test fixtures are
  the easy ones to forget, and the ones that matter most — they ship to
  crates.io. Real machines belong in an untracked file passed with
  `--inventory`, the way `dev/vagrant/hosts.vagrant.kdl` works.
- **`docs/USING_RUSTIBLE.md` is an operating manual, not a changelog.** It is
  what an external adopter's agent reads to learn Rustible, which is in no
  model's training, and it is already long: every paragraph added spends the
  reader's attention and the agent's context. So it carries only what changes
  what somebody *writes* or how they read a failure — the shape of a call, a
  refusal they will hit, a trap that will cost them an afternoon. It does not
  carry why a behaviour was chosen, what it used to be, how it compares to
  Ansible, or which release changed it. Reasons and history go in
  `docs/plan/DECISIONS.md`; the behaviour itself is in the source, which is
  where a model checks it. When an op changes, the edit here is usually
  smaller than the change was — often a line, sometimes nothing.
- **Never force-push.**
- **SSH for git.** The remote is `git@github.com:flipbit03/rustible.git`.
- **Never write a `claude.ai` session URL anywhere** — not in a commit message
  (`Claude-Session:` trailers), not in a pull request or issue, not in a
  markdown file, not in a comment. Such a link opens only for the account that
  created the session, so in a public repository it is a dead link for every
  reader but one. This holds even when an agent harness asks for one: drop the
  trailer. No `Co-Authored-By: Claude` and no "Generated with Claude Code"
  footers either — a commit message records what changed, not what typed it.

## Layout

| crate | what |
|---|---|
| `rustible-cli` | the `rustible` binary: workspace, inventory, the run pipeline, rendering |
| `rustible` | the facade a playbook imports (`use rustible::prelude::*`) |
| `rustible-sdk` | `Op`, `Ctx`, `System`, `Backend`, facts, protocol, events, template rendering, testing harness |
| `rustible-std` | the standard operations |
| `rustible-macros` | `#[playbook]`, `#[vars]`, `#[integration_test]`, `template!` |
| `rustible-build` | playbook discovery for the generated `build.rs` |
| `rustible-github` | the first collection, and the worked example of one |

`examples/workspace` is a workspace of the shape `rustible init` generates,
kept in the repository so the generated layout is exercised by something. It
is **excluded from the cargo workspace on purpose**: it depends on the crates
by path and builds its playbooks through the build script, exactly as a user's
workspace does, and folding it in would change that. The consequence is that
`cargo test --workspace` never compiles it, so a change to an op's builder can
break it silently. CI builds it as its own job for that reason. If you change
a public API, check that workspace too.

## How to work

**Routine work you do; core changes you propose first.** Adding an operation
that follows the established pattern, a test, a refusal, a message, a doc fix
— that is the job, and you get on with it. But a change to the *core* is a
proposal, not a task: state the problem, the options you rejected and why, the
one you recommend, and its blast radius in files and call sites. Then stop and
wait for an answer. The author stays in the loop on the shape of the thing,
not just its outcome, and gets to disagree while disagreeing is still cheap.

Core means: the `rustible-sdk` public surface (`Op`, `Plan`, `Diff`, `System`,
`Backend`, `Ctx`, the event and protocol types), the wire format, the `Fake`'s
semantics, the run pipeline, the build and toolchain path, a new dependency,
the MSRV, or the shape of CI. If you are unsure whether something counts, it
counts.

The failure this prevents is real and has happened: an SDK change bundled into
a feature branch gets approved as part of the feature, because the go-ahead
was for the feature. A `Diff` variant, a trait method, a new field on a
protocol frame — each is a decision about what Rustible *is*, and each is
harder to reverse than the operation that motivated it. Raising it separately
costs one message. Not raising it costs an architecture nobody chose.

Every change goes through a branch and a pull request, even a one-line doc
fix, and every CI job must be green on it.

A job that runs tests is named for the **tier** it runs (see "Testing
tiers"), then the **mechanism** it runs the code with, then what it ran
against:

| job | what it protects |
|---|---|
| `Lint: fmt, clippy, docs` | the code is well-formed and documented |
| `Test (T1): unit & fake (Linux)` | T1: everything a plain `cargo test` runs, chiefly pure functions and ops against the `Fake` |
| `Test (T1): unit & fake (Linux, newest dependencies)` | a new workspace, which has no lockfile, builds, and T1 passes, with the newest version of every dependency. Red can be a dependency's release rather than the change: `[NEWEST-DEPS]` in `docs/plan/DECISIONS.md` says what to do |
| `Build: MSRV 1.95` | the floor stays 1.95 |
| `Build: example workspace` | `examples/workspace`, which the cargo workspace never compiles |
| `Build: cross-compile (example workspace)` | `rustible playbook build`, and that playbooks build for every target from a Linux machine with only Rust installed, macOS included |
| `Test (T1): rust-analyzer (example workspace)` | what rust-analyzer shows for `template!`, which it expands without naming the call's file: the errors the build reports, and no others |
| `Test (T1): unit & fake (macOS)` | T1 on macOS: the `#[cfg(target_os = "macos")]` tests, and the launch scripts under bash 3.2 and the BSD tools |
| `Test (T3): macOS runner (local connection)` | T3 on the runner itself, over a local connection: `hello` once (facts), `mac` twice (escalated), and `macbrew` installing twice and then removing twice (as the login user) |
| `Test (T2): Docker (Debian/Ubuntu/Alpine)` | T2 |
| `Test (T3): VM (Debian 12/x86_64)` | T3, on a KVM-accelerated guest |
| `Test (T3): VM (Debian 12/aarch64)` | T3, on an emulated guest |

Keep that shape when adding a job: `<verb> (<tier>): <mechanism> (<what it
ran against>)`, and `<verb>: <mechanism>` for a job that runs no tests. A job
runs one tier; one that would run two is two jobs. The tier is added to the
mechanism, never put in its place, because the two answer different
readers. The tier tells a contributor which kind of test broke, in the words
this file and every test header use, and so where the fix goes. The
mechanism tells someone who has never opened this file what broke and where
it ran. Lint and tests are deliberately separate jobs, because one says the
code is malformed and the other says it is wrong, and a single red tick
covering both is ambiguous. The table lists the jobs; nothing here states
how many there are, because a count goes stale the moment CI changes.

To work against your checkout rather than the published crates — which is what
you want when changing Rustible itself — build the CLI from the tree and point
a workspace at it by path:

```sh
cargo install --path crates/rustible-cli --locked
rustible init --path-deps /path/to/rustible /path/to/workspace
```

Before pushing, run what CI runs:

```sh
make                # fmt, clippy, test, rustdoc, example workspace
make integration    # the container tier, T2; needs docker
make rust-analyzer  # template! as rust-analyzer shows it; needs rust-analyzer
make cross-build    # every playbook for every target; fetches zig, takes minutes
```

which is these, in the order that fails soonest:

```sh
cargo fmt --all --check
cargo run -p rustible-cli -- --workspace examples/workspace fmt --check   # playbooks, which cargo fmt skips
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace -- -D warnings                      # the test API compiled out
cargo clippy --manifest-path examples/workspace/Cargo.toml --all-targets -- -D warnings
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --lib --all-features
cargo build --manifest-path examples/workspace/Cargo.toml
RUSTIBLE_INTEGRATION=1 cargo test -p rustible-std --tests   # needs docker
RUSTIBLE_RUST_ANALYZER=1 cargo test -p rustible-macros --test rust_analyzer   # needs rust-analyzer
cargo run -p rustible-cli -- --workspace examples/workspace playbook build --all --target <TRIPLE>   # one --target per triple
```

`make vm-test` is absent from that list only because it needs vagrant and a
minute of your time. CI runs it on both architectures; see "The machine tier".
The newest-dependencies job is absent because its result depends on what was
released that day, not only on your change.

`#![deny(missing_docs)]` is on in every library crate, so a new public item
without documentation does not compile.

## Writing an operation

The shape matters more than the code, and there is already a checklist for it:
**`docs/06_BUILD_PLAN.md` section 4** lists what an op ships, from the builder
to the harness test. Read that first.

Then read one existing op end to end. **Start with
`crates/rustible-std/src/sysctl.rs`** — at ~760 lines it is short enough to
finish and has every part: pure planning functions over file text, a `check`
that returns a typed intent, an `apply` that executes it, the intent's
`diff`, and a test module split into `// ---- pure ----` and
`// ---- Fake ----`. `crates/rustible-std/src/ssh/authorized_keys.rs` is the
model for anything that belongs to a user; `systemd.rs` and `user.rs` are the
deepest but they are 2,300 and 2,750 lines, so read them for a specific
question rather than for orientation.

A new op is a module in `crates/rustible-std/src/`, declared with `pub mod
<name>;` in that crate's `lib.rs` — a file for a small op, a directory with a
`mod.rs` for a family like `file` or `ssh`. That declaration is the only
wiring: **ops are not re-exported through the `rustible` prelude**, which
carries `Ctx`, `Result` and the macros and no operations at all. A playbook
names the op's module itself, `use rustible_std::{apt, file};`, so nothing
else has to be told the op exists.

Two obligations beyond the code. Add a `docs/plan/DECISIONS.md` entry with its
`Reverse:` clause for any decision a reader would otherwise have to
reconstruct — the shape you rejected, a refusal you chose, a tool you drive
and why. Adding an op that follows the existing pattern needs no entry. And if
the vision doc does not cover the op's concept — the desired state it
manages, the Ansible module it replaces, a guarantee or a refusal class it
adds — say so in the pull request and propose the amendment in those terms,
never the op's internals; do not edit `docs/01_VISION.md` yourself.

- **One type per desired state, named for it**: `apt::Present`, `apt::Absent`,
  `systemd::Enabled`. Never a `state:` enum parameter. Things that are
  genuinely actions get verbs and always report changed: `systemd::Restart`,
  `shell::Command`.
- **`check` does all the thinking** and produces the op's **intent**: a type
  of its own (`type Intent` on the `Op`) whose typed fields say what `check`
  observed and decided. **`apply` executes that intent**, rather than
  inspecting the system again or planning again, and `ctx.step` renders the
  step's `Diff` from the same value with `Intent::diff`, so what is reported
  is what runs. That is what lets the `Fake` tests plant a tool's effect and
  check the result. Prefer an enum when `apply` has distinct branches, and
  hold decisions, not payloads the op already has: `apply` still gets
  `&self`. A read-only op uses `type Intent = Infallible` and its `apply` is
  `match intent {}`.
- **An intent never contains a `Diff`, and `apply` never reads one.**
  `struct ThingIntent(Diff)` compiles, passes every test, and restores the
  seam the intent exists to close: an `apply` deciding from display strings,
  where rewording a report changes what runs. `Diff` is opaque outside the
  SDK for this reason — it can be built and rendered, never matched or read
  field by field — so the only way left to cheat is parsing one of its string
  forms (`render()`, `{:?}` or its JSON), and that is caught in review. The
  one structural exception is a composite op, whose intent holds its
  children's *intents*, never their diffs.
- **A step that would change has no output in check mode.** The intent
  carries what `check` observed and decided and nothing `apply` will
  produce; there is no prediction to fill in, and `apply` reads for itself
  whatever its output needs beyond the intent (a gid to report, a digest).
  A later read of a would-change step's output in playbook code under
  `--check` ends the innermost enclosing `ctx.block` (or that host's dry
  run) with a warning; nothing fails (vision 12). Read inside an op's
  `check`, it fails that step.
- **Refuse, do not invent — in a real run.** An operation that manages a user
  does not create the group it references, and `authorized_keys` does not
  create the home. Fail naming the operation the author wanted. Under
  `--check`, a prerequisite another step in the run could create (a group, an
  account, a parent directory, a unit) is *not* refused: report `would
  change`, with the diff showing the state you would set or saying what it
  waits for (name the prerequisite when you know it by name). Gate that on
  `sys.check_mode()`, so a real run's `check` still refuses; a dry run's plan
  never reaches `apply`. A refusal about the machine itself — not root, wrong
  platform, a masked unit, `systemctl` unable to answer, no `usermod` on
  BusyBox — holds in both modes, and the tolerance must not swallow it.
  Check what the Ansible module does before deciding a refusal, and cite the
  line. Ansible is the starting point, not the authority: follow it unless
  there is a reason not to, and record a divergence and its reason in
  `docs/plan/DECISIONS.md`. (It is followed today for an *existing*
  account's missing group and for keys for an account that does not exist,
  both refused under check mode.)
- **Every message is read by someone at 2am.** Name the thing, say why, say
  what to do about it.
- **Secrets are taken as `&Secret`, and masking is the SDK's job.** A
  `Secret` registers itself with the run's masker, which masks every event
  as it leaves the binary. A secret the op receives any other way, or
  derives itself (a URL's password, `base64(user:pass)`), it registers with
  `rustible_sdk::mask::register`. It formats a `Secret`'s plaintext into
  nothing but the command stdin, file or request that needs it, and masks
  nothing itself, except as the next rule says.
- **Cut or reshape only after `mask::apply_prefix`.** Text that may hold a
  secret and that the op cuts or reshapes before emitting it (a server's
  answer it quotes, a body its diff shows) goes through
  `rustible_sdk::mask::apply_prefix` first, and the op cuts and reshapes
  what that returns: the run masks events as they leave, and by then a
  secret cut in two, or with its whitespace collapsed or its control
  characters escaped, no longer matches.
- Everything the operation does to the machine goes through `sys`, including
  reads, so the `Fake` is meaningful. **`clippy.toml` enforces this**: an op
  reaching for `std::fs` or `std::process::Command` fails the lint job, with
  the `sys` method to use instead in the message. The crates that legitimately
  own real I/O — `rustible-sdk`, which implements the `Local` backend,
  `rustible-cli`, which runs on the operator's own machine, `rustible-macros`,
  whose `template!` reads template files at compile time, and build scripts
  and CLI test harnesses — opt out at the crate level with a reason. Op crates
  do not, and are already clean.

## Testing tiers

Three, numbered by what a test needs in order to run. Each one sees
something the tier below it cannot, and each costs more to run than the tier
below it:

| tier | what it is | sees what the tier below cannot | where it runs | cost |
|---|---|---|---|---|
| T1. in-process | everything a plain `cargo test` runs with nothing installed: chiefly pure functions and ops against the `Fake` backend (below) | — | `cargo test` | free |
| T2. container | ops against real distributions | how a real tool behaves, rather than what the `Fake` believes | `make integration`, and CI | seconds, needs docker |
| T3. machine | playbooks against a real machine, with its own kernel, init and `sudo`, all real, and no harness: a Linux VM over SSH, or in CI also the macOS runner itself over a local connection | what the container harness cannot give. Structurally: its own kernel and `/proc/sys`, and a real boot. By the harness's choice: every body runs as root, so no non-root login escalates through the host's sudoers, and nothing connects over SSH. Only the VM exercises the SSH transport. And a target no container can be, macOS (there is no macOS container), which only the macOS runner covers: the Darwin probe, the Mach-O build through zig, launchd and brew | `make vm-test`, and CI; on a mac, by hand, the steps of `ci.yml`'s "Run playbooks against this mac" | minutes, needs vagrant for the VM |

The container images in use are `debian:12`, `ubuntu:24.04`, `alpine:3.20`,
`jrei/systemd-debian:12` and `jrei/systemd-ubuntu:24.04`. In the machine tier,
the VM converges three playbooks and has one refused at launch, on each of
two architectures, and the macOS runner runs `hello` once, `mac` twice, and
`macbrew` installing twice and then removing twice, against itself.

**What "in-process" means.** T1 is a plain `cargo test` with nothing
installed beyond the Rust toolchain: no docker, no VM, no network beyond
loopback, no root, nothing set up on the host. The label means in the test
run, on the developer's machine, with no environment; it does not mean one
OS process. The CLI's tests in `crates/rustible-cli/tests/` spawn the built
`rustible` binary and `rustible-macros`' trybuild UI tests run the compiler,
and both are T1 because they need nothing beyond the Rust toolchain. The T2
tests in `crates/rustible-std/tests/` are compiled by the same `cargo test` and
skip themselves, without `RUSTIBLE_INTEGRATION=1`. Some T1 tests also need a
rustup component besides the compiler. `rustible-build`'s clippy test and the
CLI's `rustible fmt` tests need clippy and rustfmt, and fail without them.
`rustible-macros`' rust-analyzer test skips itself without
`RUSTIBLE_RUST_ANALYZER=1` and runs in its own CI job (`make rust-analyzer`).
What T1 cannot see:

- **What a tool really does.** The `Fake` models what we believe `useradd`,
  `apt-get`, `systemctl` or `chown` does; that `chown` clears setuid showed
  up only at T2.
- **Real permissions and ownership, real processes and users**, and the
  differences between distributions.
- **A kernel (`/proc/sys`), an init system, `sudo`, SSH.**
- **The `Fake`'s own blind spots**: a command answers the same way every
  time, and `argvs()` drops stdin. See "Traps that make a test pass while
  proving nothing".

**All three tiers run in CI**, the machine tier as a VM on both architectures
and as the macOS runner. GitHub's Linux runners expose `/dev/kvm`, so the
x86_64 guest is genuinely accelerated and the aarch64 one is interpreted by
qemu. Run T3 locally anyway while writing an op: iterating against a machine
you already have up beats waiting on a runner.

### Choosing a tier

Put a test in the *lowest* tier that can actually fail for the right reason.
A test in too high a tier is slow and flaky; a test in too low a tier passes
while the thing is broken.

- **T1, for everything the code decides by itself.** It holds two kinds of
  test, and choosing between them is an authoring choice, not a tier:
  - **A decision made from data** (parsing, planning, diffing) goes in a
    pure function and is tested with strings in, strings out: no `Fake`, no
    `System`.
  - **An op's behaviour** (satisfied, change, apply, failure, refusal) is
    tested against the `Fake`, which lets you plant a tool's output and
    assert on the op's reaction.

  The split shapes the op. `check` does all the thinking and `apply`
  executes the intent rather than re-inspecting, so the logic can live in
  pure functions and the `Fake` can plant a tool's effect between the two.
- **T2, when the answer comes from a real tool.** This is the source of
  truth for how `useradd`, `apt-get`, `systemctl` and friends behave, and it
  has earned it: it caught that `useradd` refuses to create a private group
  when one already carries the name, and that `chown` clears setuid. A fake
  models what you *believe*; a container shows what is.
- **T3, for what needs a real machine**: its own kernel, init and `sudo`,
  all real, with no harness in between. In CI that is a Linux VM over SSH
  (`make vm-test`) or the macOS runner itself over a local connection; only
  the VM exercises the SSH transport. What it gives that the container
  harness cannot is short and specific, and comes in three kinds. Structural,
  because a container is not a machine: its own kernel and `/proc/sys` (a
  container shares the host kernel, so a write is refused or hits the
  *host*), and a real boot (`systemd_images` runs systemd as pid 1 in a
  privileged container, enough for the systemd ops, but on the host's
  kernel and cgroups). The harness's choice: every body runs as root, so no
  non-root login escalates through the host's sudoers (a body can still
  install `sudo` and use it, as `it_systemd.rs` does), and nothing connects
  over SSH. For the `/proc/sys` item, `it_sysctl_present.rs` says so in its
  own header — it runs with `.apply_now(false)` and asserts only on the
  drop-in file, because the live write is not available to it. And a target
  no container can be, macOS (there is no macOS container), which only the
  macOS runner covers: the Darwin probe, the Mach-O build through zig,
  launchd and brew.

If a new op needs nothing from T3, it does not need a T3 test. Say so
in the pull request rather than adding a step to the playbook for symmetry.

### Where tests go, and how to write them

Choosing the tier is the judgement; this is the mechanism.

**An op's T1 tests live in its own file**, in a `#[cfg(test)] mod tests`
at the bottom. Every module in `rustible-std` that has tests does this — all
twenty of them; `lib.rs` and `ssh/mod.rs` only re-export — and none has a
separate unit-test file. Inside it, separate the two kinds of test with a
banner comment — `sysctl.rs` and `hostname.rs` use `// ---- pure ----` and
`// ---- Fake ----`, which is the pair to copy; older modules use their own
wording.

```rust
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustible_sdk::backend::Fake;
    use rustible_sdk::event::Collect;

    use super::*;

    /// `System::fake(..)` is how every op reaches a `Fake`; several modules
    /// wrap it in a local helper like this one because they call it often.
    fn sys(fake: &Arc<Fake>) -> System {
        System::fake(fake.clone(), Arc::new(Collect::default()))
    }

    // ---- pure ----

    #[test]
    fn plan_appends_to_an_empty_file() {
        // Strings in, strings out. No Fake, no System.
    }

    // ---- Fake ----

    #[test]
    fn change_then_apply_writes_exactly_what_the_plan_said() {
        // `.with_file`, `.with_dir` and
        // `.with_cmd(program, Some(&["arg"]), status, stdout)` build the box
        // the op will see; `None` for the args matches any argv.
        let fake = Arc::new(Fake::new().with_file("/etc/thing", "before\n"));
        let s = sys(&fake);
        let op = Present::new("thing", "after");

        let Plan::Change(intent) = op.check(&s).unwrap() else {
            panic!("expected change")
        };
        // Assert the rendered diff verbatim: it is what a user reads.
        assert_eq!(intent.diff().render(), "thing:\n  /etc/thing: before -> after\n");

        // `apply` takes the intent `check` produced.
        op.apply(&s, intent).unwrap();

        // Read the box back: `.content(path)`, `.argvs()`, `.commands()`.
        assert_eq!(fake.content("/etc/thing").unwrap(), "after\n");

        // And the op is now satisfied, which is idempotence at T1.
        assert!(matches!(op.check(&s).unwrap(), Plan::Satisfied(_)));
    }
}
```

`Plan` is `Satisfied` or `Change`; a refusal is an `Err`. Assert it on the
message and not the kind, with the same `.chain()` the container tests use:

```rust
let err = op.check(&s).unwrap_err().chain();
assert!(err.contains("no such group `wheel`"), "{err}");
```

`System::fake(fake.clone(), Arc::new(Collect::default()))` is the whole
wiring. `with_check_mode(true)` is a consuming builder on it —
`System::fake(..).with_check_mode(true)` — and gives you the dry `System` a
check-mode test needs. A test that runs steps rather than `check` and
`apply` builds its `Ctx` with `rustible_sdk::testing::ctx(sys)`; a playbook
is handed its `Ctx` and cannot build one. A check-mode step through
`ctx.as_user(name)` (any account but root and the process's own user) first
runs `id -u <name>` as the process's own user, so a `Ctx`-level `Fake` test
plants it: `.with_cmd("id", Some(&["-u", name]), 0, "1000\n")`, or a
non-zero status for an account that does not exist yet.

All of this is the test API, behind the `testing` feature of `rustible-sdk`
(and of `rustible`, which re-exports `#[integration_test]` only with it).
`rustible-std` enables it in `[dev-dependencies]`, and a crate whose tests
start using it needs the same line there, never in `[dependencies]`:

```toml
[dev-dependencies]
rustible-sdk = { workspace = true, features = ["testing"] }
rustible = { path = "../rustible", features = ["testing"] }  # only for #[rustible::integration_test]
```

**T2 lives in `crates/rustible-std/tests/it_<op>.rs`** — usually one file
per op, sometimes one per state or per toolset where the behaviour genuinely
differs (`it_apt_present.rs` / `it_apt_absent.rs` / `it_apt_latest.rs`,
`it_user_group.rs` / `it_user_busybox.rs`). The
name must use underscores: it is both the cargo `--test` target and the crate
name the harness reads at compile time. Each new file is another musl build,
so prefer adding cases to one file over adding files.

```rust
//! Docker integration test for `thing::Present` (vision 8, T2).

use rustible::prelude::*;                        // Ctx, Result, ensure!, bail!
use rustible::sdk::testing::changed_then_ok;
use rustible_std::thing;

#[rustible::integration_test(images = ["debian:12", "ubuntu:24.04"])]
fn present_changed_then_ok(ctx: &mut Ctx) -> Result<()> {
    ctx.sys().mkdir_all("/etc/thing.d")?;        // everything through `sys`

    changed_then_ok(ctx, "the step name", || thing::Present::new("x"))?;
    assert_eq!(ctx.sys().read_to_string("/etc/thing.d/x")?, "x\n");

    // A refusal is asserted on its message, not its kind.
    let err = ctx
        .step("refuses without the directory", thing::Present::new("y"))
        .unwrap_err()
        .chain();
    assert!(err.contains("does not exist"), "{err}");
    Ok(())
}
```

Those three `use` lines are the whole preamble: `Ctx` and `Result` come from
`rustible::prelude`, the helper from `rustible::sdk::testing`, and the op from
`rustible_std`. The body runs *inside* the container, so `ctx.sys()` is a real
system.

- `images = [...]` runs stock images as-is. **`systemd_images = [...]`** boots
  the image with systemd as pid 1 first, and is what the systemd ops use; at
  least one of the two lists is required. The two that work are
  `jrei/systemd-debian:12` and `jrei/systemd-ubuntu:24.04`:

  ```rust
  #[rustible::integration_test(systemd_images = ["jrei/systemd-debian:12"])]
  ```
- `changed_then_ok(ctx, name, || op)` takes a **closure that rebuilds the op**,
  applies it twice, and requires `changed` then `ok`. It is the assertion the
  tier exists for.
- Assert refusals on the message, not the error kind:
  `.unwrap_err().chain()` and `assert!(err.contains(...))`.
- `RUSTIBLE_INTEGRATION_IMAGES=debian:12` narrows a run while iterating; there
  is a 600-second timeout per body.

**T3 is a step in `examples/workspace/playbooks/vagrant.rs`**, the
playbook `make vm-test` runs, or, for a macOS target, a step in `mac.rs`
(escalated) or `macbrew.rs` (as the login user), which the macOS runner job
runs twice with the recap grepped. There is no separate test file: the assertion is
that the step is in that playbook and the second run reports `ok`. What a
single playbook cannot show is a login chosen per playbook and a launch as
another `escalate_user`, so `vagrant_login.rs` runs after it, logging in as an
account it creates, and `vagrant_escalate_user.rs` after that, escalating to
two. A step that must fail is caught, which the recap counts `recovered`, and
its count goes in `vm-test.sh`'s `recovered_per_run`; a playbook whose launch
must fail is run once on its own, as `vagrant_login_escalate.rs` is.

### Traps that make a test pass while proving nothing

Each of these has already produced a test that could not fail.

- **Check-mode behaviour only shows under check mode.** Asserting that a
  step's output is unavailable, or that a missing prerequisite is tolerated,
  inside a T2 body is vacuous, because harness bodies run with check mode
  off. A review found exactly this in a merged Alpine test (it asserted on a
  prediction, back when there were predictions). To test a dry run, take a
  dry twin of the body's `Ctx` with `testing::dry(ctx)`: the same machine,
  check mode on, its steps numbered in the same run — see
  `crates/rustible-std/tests/it_user_group.rs`.
- **The `Fake` models files well and commands badly.** `spawn` returns the
  *first* canned entry matching the program, and `with_cmd` consumes `self`,
  so there is no way to make a command answer differently on a second call. An
  op that reads its state with a command therefore cannot express
  changed-then-ok against the `Fake` at all. Where the state is a *file*, you
  can drive the second answer by writing into the Fake between the two checks
  — the builders consume `self`, so this goes through the `Backend` trait, as
  `sysctl.rs:756` does:

  ```rust
  rustible_sdk::backend::Backend::write(&*fake, Path::new(PROC), b"1\n")?;
  ```

  There is no equivalent for a command. If you hit that, it is a design
  signal: reading state through a file that `sys` can serve is more testable
  than shelling out for it.
- **A file's final mode does not say what was asked.** The `Fake` models
  `chown` as Linux does — it clears setuid, and setgid with group execute, on
  anything but a directory, even to the owner the file already has, and a
  rewrite through `write` loses them the same way `Local::write` does — so an
  op that sets the mode before the owner, or not at all after a rewrite, now
  fails against the `Fake`. What it cannot show in the final state is a call
  that changed nothing: a `chown` that changes the owner needs root, and one
  that doesn't is a needless call that also clears setuid, and on a 0600 file
  leaves no trace at all. Assert on the calls for that: `fake.attr_calls()`
  records every `set_mode` and `set_owner` in order (`fake.chowns()` and
  `fake.chmods()` filter it), as `authorized_keys`'s
  `a_mode_repair_issues_no_chown_when_the_owner_is_already_right` does. The
  calls a fixture makes through `Backend::set_*` are recorded too, so a test
  that plants attributes takes the log's length first and asserts on what
  follows (the `planted` offset there). The `Fake` models `chown` as root
  does and does not know which user runs the op, so a `chown` never fails
  with `EPERM` there; only a real run shows that.
- **`Fake::argvs()` drops stdin.** An op that pipes a payload into a tool must
  assert with `fake.commands()` and read `CmdSpec.stdin`, or the test silently
  ignores the entire payload.
- **The harness images are minimal.** They are not "a Debian box": stock
  `debian:12` has no `/etc/sysctl.d`, and several common tools are absent. If
  the tool your op drives is not in the image, T2 cannot test the op
  without first installing it — which is a test of `apt::Present` wearing your
  op's clothes, and a reason to reach for T3 instead.
- **The backend forces `LANG=C` and `LC_ALL=C`** on every command, which is
  why parsers here do not defend against localised output. Do not add
  defences the environment makes unnecessary, and do not rely on a locale.

### The machine tier

`dev/vagrant/` holds two Debian 12 guests, `x86` and `arm`, from one
multi-architecture box: vagrant-libvirt on Linux, vagrant-qemu on macOS. The
VM's CI jobs name their distribution — `Test (T3): VM (Debian 12/x86_64)` —
because the VM is distribution-specific where the container tier is not: one
guest is one distro. A second distribution means a second pair of jobs, and
the distro is matrix data so the name cannot go stale. CI's other T3 machine,
the macOS runner, runs `hello`, `mac` and `macbrew` against itself over a
local connection, so it does not exercise SSH; the rest of this section is the
VM. `docs/DEVELOPING.md` is the per-platform setup. The loop:

```sh
make vm-up          # the guest whose architecture matches this host
make vm-ssh         # a shell in it, passwordless sudo
make vm-test        # each playbook, twice
make vm-status      # what is up, and the inventory naming it
make vm-destroy     # give the disk back
make vm-orphans     # domains left behind by a deleted checkout
```

`make vm-up` brings up **only** the guest matching this host's architecture,
because that is the one marked `autostart` — and the one `vm-ssh` reaches
without being told which. The other architecture is always emulated, so it is
opt-in by name: `make vm-up-arm`, `make vm-up-x86`. Both spawn fast; the
emulated one is slow to *work in*, not slow to start.

`make vm-test` runs `examples/workspace/playbooks/vagrant.rs` **twice**, then
`vagrant_login.rs` and `vagrant_escalate_user.rs` twice each, and fails unless
each second run reports nothing changed and nothing failed, and every run
recovered exactly the failures its playbook catches on purpose. The
second run is the test. A first run reporting `changed` proves only that the
op did something; an op that rewrites a correct file every pass reports
`changed` too. Last, `vagrant_login_escalate.rs` runs once and must be refused
at launch, saying the login came from its `ssh_user`. Limit it with
`make vm-test HOSTS=vagrant-arm`.

To drive the machines yourself — a dry run, more verbosity, a playbook of your
own — use the inventory `vagrant up` generates. Do not paste it into a tracked
file; that is what `--inventory` is for:

```sh
rustible --workspace examples/workspace \
         --inventory dev/vagrant/hosts.vagrant.kdl \
         playbook run vagrant --check -v
```

Three things that will bite you:

- **Under libvirt, only one of the two machines may exist at a time.** They
  share one box volume in libvirt's storage pool, and each machine's disk is a
  copy-on-write overlay on it, so giving one machine the other architecture's
  image corrupts the one you left behind. `vagrant up` refuses and names the
  `vagrant destroy` to run. macOS has no shared pool and no restriction.
- **Destroy the machines before deleting a checkout or a git worktree.** The
  state tying a libvirt domain to Vagrant lives in `dev/vagrant/.vagrant/`;
  remove that first and the domain keeps running with nothing able to stop it.
  `make vm-orphans` finds them and prints the `virsh` commands.
- **`make vm-test` destroys and recreates the guests before it runs**, because
  a guest that converged an hour ago makes both runs report `ok` and passes
  the suite having exercised only the satisfied path. It also asserts the
  *first* run changed something, so a recreate that did not take fails loudly
  instead of passing vacuously. `make vm-test QUICK=1` skips the recreate for
  iteration and says on stderr that what it ran is not the full test. CI
  passes `FRESH=1` instead, having just brought the guest up itself: no
  recreate, every assertion kept.

**A test that pins a deadlock or a hang needs a time bound**, or a regression
hangs instead of failing and wedges CI until the workflow timeout.

## TLS, and why zig

Rustible speaks TLS in `rustible_std::http` (`Download` and `Request`), which
`rustible-github` builds on; the provider is `ring`, which is why a C
toolchain exists at all.

Every build goes through `cargo_zigbuild::Build` (`describe.rs`), which points
`-C linker=` and `CC_<triple>` at wrapper scripts that exec `rustible zig cc`;
the hidden `rustible zig` subcommand and the `argv[0]` dispatch at the top of
`main` are the other half. Two measured non-obvious things (`docs/plan/M8.md`):
the describe build passes `--target <host>` like every other, or cargo-zigbuild
leaves the C compiler alone; and build scripts link with the *host* linker, so
`wire_host_linker` points that at zig too.

The container-tier (T2) harness (`rustible-sdk::testing`) is the one build
not on zig, on purpose — every playbook links the SDK. It uses the
developer's C compiler, like it uses docker.

## Platforms

Rustible **runs from** Linux and macOS, x86_64 and aarch64, and **manages**
Linux (any libc) and macOS, both architectures. Any controller builds for any
target.

Every operation declares where it runs and refuses the rest by name. On a mac
`/etc/passwd` lists only system accounts and there is no `/proc`, so `user`
(except `user::Existing`), `group`, `hostname`, `sysctl`, `apt` and `systemd`
refuse it; `user::Existing` and `ssh::authorized_keys`' `for_user_name` look
the account up in Open Directory instead (`id -P`, and `dscl` for
`user::Existing`'s groups); the portable ops carry an explicit `Linux | Macos`
match; `brew` is the mac's package op.
`docs/plan/reports/MACOS-TARGET-SPIKE.md` is the measurement.

Operations run on the target, including lookups (vision 5.1), so
`rustible_github::UserKeys` needs network egress from the target rather than from the
controller.
