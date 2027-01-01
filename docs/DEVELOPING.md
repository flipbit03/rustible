# Developing Rustible

Most work here needs a Rust toolchain and a C compiler. Two extra tiers exist
for testing against real systems, and this file is how to turn them on.

```sh
make            # fmt, clippy, test, rustdoc, and the example workspace
make integration    # the container tier, T2: needs docker
make rust-analyzer  # template! as rust-analyzer shows it: needs rust-analyzer
make cross-build    # every playbook for every target: fetches zig, takes minutes
make vm-up          # a virtual machine
make vm-test        # the machine tier, T3: needs vagrant
```

## The three tiers, and when to reach for the machine one

Each sees something the tier below it cannot, and costs more to run: free,
seconds, minutes. A test goes in the lowest one that can fail for the right
reason (`CLAUDE.md`, "Choosing a tier").

- **T1, in-process** (`cargo test`, always). Everything a plain `cargo
  test` runs with nothing installed beyond the Rust toolchain: no docker,
  no VM, no root, no network beyond loopback. Chiefly **pure functions** and
  the **`Fake` backend** (parsers, planners, and an op's own behaviour), plus
  the CLI's tests of its built binary and the macros' trybuild UI tests:
  "in-process" means no environment, not one OS process. The T2 tests in
  `crates/rustible-std/tests/` skip themselves there, without
  `RUSTIBLE_INTEGRATION=1`, and so does `rustible-macros`' rust-analyzer
  test without `RUSTIBLE_RUST_ANALYZER=1` (`make rust-analyzer`, which needs
  the rust-analyzer component). It sees nothing real: the `Fake` models what we
  believe a tool does, and there are no real permissions, ownership,
  processes, users or distributions, and no kernel, init, `sudo` or SSH.
- **T2, containers** (`make integration`). Real distributions, real package
  managers, real `useradd`. They caught that `useradd` refuses to create a
  private group when one already carries the name, and that `chown` clears
  setuid.
- **T3, machines** (`make vm-test`). A real machine: its own kernel, init and
  `sudo`, all real, with no harness. In CI that is a Linux VM over SSH, which
  `make vm-test` drives, or the macOS runner itself over a local connection;
  only the VM exercises the SSH transport. It gives what the container harness
  cannot. Structurally: its own kernel and `/proc/sys` (a container shares the
  host kernel, so `sysctl` writes are refused or leak to the host), and a real
  boot (a harness container runs systemd as pid 1 only in `systemd_images`
  mode, privileged, on the host's kernel and cgroups). By the harness's
  choice: every body runs as root, so no non-root login escalates through the
  host's sudoers, and nothing connects over SSH. And a target no container
  can be, macOS (there is no macOS container), which only the macOS runner
  covers: the Darwin probe, the Mach-O build through zig, launchd and brew.
  On a mac, the steps of `ci.yml`'s "Run playbooks against this mac" are the
  way to repeat that half by hand.

A CI job that runs a tier names it, so a red `Test (T2): Docker
(Debian/Ubuntu/Alpine)` is the container tier failing.

**All three run in CI**, the machine tier as a VM on both architectures and as
the macOS runner. So why run the VM locally at all? Two reasons. Iterating
against a machine you already have up is far faster than waiting for a runner.
And a real machine in front of you is the only way to find out what an
operation *should* do before you have written the assertion — which is the
tier's actual value, and not something a green tick provides.

## What it costs

A guest whose architecture matches the host, on a host with hardware
virtualisation, is accelerated. Everything else is qemu's TCG interpreter,
which is an order of magnitude slower but works everywhere. Measured on the
two machines this was developed on:

| host | guest | acceleration | `vagrant up` from destroyed |
|---|---|---|---|
| macOS, Apple silicon | aarch64 | HVF | 17 s |
| macOS, Apple silicon | x86_64 | TCG | 37 s |
| Linux x86_64, no `/dev/kvm` | x86_64 | TCG | 63 s |
| Linux x86_64, no `/dev/kvm` | aarch64 | TCG | 103 s |

A Linux host with `/dev/kvm` boots its own architecture in seconds. Whether
you have one is `test -e /dev/kvm`; a VM that is itself a guest usually does
not, unless nested virtualisation is enabled on the hypervisor. The Linux
machine those numbers come from is one of those, which is why even its own
architecture is interpreted, and why emulated x86_64 on a Mac beats it.

Also install `qemu-efi-aarch64` before reaching for the aarch64 guest on
Linux; `vagrant up` says so by name if it is missing.

`vagrant up` says which of those three cases you are in before it starts, so a
slow boot is something you were told about rather than a mysterious hang. It
does not print a duration: the table above is two machines, and yours is not
one of them.

`make vm-test` itself takes a few minutes on an accelerated guest and over
ten on an emulated one, much of it the 50 MiB file `vagrant.rs` moves through
the escalation helper. It is slow, not stuck.

Disk: the box is ~841 MB unpacked under `~/.vagrant.d/boxes`, plus ~415 MB of
it uploaded into libvirt's storage pool. Each machine's own disk is a
copy-on-write overlay that starts near zero and grows with what you install;
a `make vm-test` run adds about 250 MB of test files to each guest.
`make vm-destroy` takes the machines away; `vagrant box prune` takes the boxes.

## Setup: Linux

The libvirt provider. On Debian or Ubuntu:

Vagrant itself is **not in Ubuntu's archive** any more — the distribution
dropped it after HashiCorp's licence change — so it comes from HashiCorp's own
repository:

```sh
wget -qO- https://apt.releases.hashicorp.com/gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/hashicorp-archive-keyring.gpg
echo "deb [signed-by=/usr/share/keyrings/hashicorp-archive-keyring.gpg] \
https://apt.releases.hashicorp.com $(lsb_release -cs) main" \
  | sudo tee /etc/apt/sources.list.d/hashicorp.list
sudo apt-get update
sudo apt-get install -y vagrant
```

Then libvirt, qemu and the firmware, which *are* in the archive:

```sh
sudo apt-get install -y \
    libvirt-daemon-system libvirt-clients \
    qemu-system-x86 qemu-system-arm qemu-utils \
    qemu-efi-aarch64 ovmf dnsmasq-base ebtables iptables \
    ruby-dev libvirt-dev gcc make pkg-config
vagrant plugin install vagrant-libvirt
sudo usermod -aG libvirt,kvm "$USER"
newgrp libvirt        # or log out and back in
```

- **`vagrant-libvirt` is a Vagrant plugin, not an apt package.** `apt-get
  install vagrant-libvirt` finds nothing. The `ruby-dev libvirt-dev gcc make
  pkg-config` line is what lets the plugin build its native extension.
- `qemu-system-arm` and `qemu-efi-aarch64` are what make the aarch64 machine
  possible; without them `make vm-up-arm` fails at `up`, naming the firmware.
- `dnsmasq-base` is what libvirt's NAT network needs. Without it `vagrant up`
  dies on `Unable to find 'dnsmasq' binary in $PATH`.
- `libvirt-clients` provides `virsh`, which the Vagrantfile calls (see
  "On Linux it is one architecture at a time" below).
- `newgrp libvirt` matters: the group is granted but not active in a shell
  that was already open, and `vagrant up` fails to connect to libvirt with a
  permission error that does not mention groups.

CI installs from the same repository and the same package list, so this route
is exercised on every pull request. It is not byte-identical: CI passes
`--no-install-recommends`, installs only the qemu for the architecture that
job runs, and skips `ovmf` (x86 UEFI, which the guests here do not need but
which costs nothing on a workstation).

Check it:

```sh
virsh -c qemu:///system list --all     # should print an empty table, not an error
make vm-up && make vm-test
```

## Setup: macOS

The qemu provider, since libvirt is a Linux hypervisor stack.

```sh
brew trust --cask hashicorp/tap/hashicorp-vagrant
brew install --cask hashicorp-vagrant
brew install qemu
vagrant plugin install vagrant-qemu
```

- `brew trust` first: the cask is in HashiCorp's own tap, and `brew install`
  refuses an untrusted third-party cask before it will run it.
- The cask puts the binary at `/usr/local/bin/vagrant`, which is on an
  interactive shell's PATH but not necessarily on a non-interactive one. If a
  script cannot find `vagrant`, that is why.
- The aarch64 machine is the accelerated one here (HVF), and it is the one to
  reach for. The x86_64 machine works and is slow.

Check it:

```sh
vagrant --version
make vm-up && make vm-test
```

## The machines

Defined in `dev/vagrant/Vagrantfile`: `x86` and `arm`, both Debian 12 from
`cloud-image/debian-12`, 4 CPUs and 2 GB each. Same distribution on both, so a
difference between them is a difference in architecture and nothing else.

```sh
make vm-up          # the one matching this host's architecture
make vm-up-x86
make vm-up-arm
make vm-status      # what is up, and the inventory that names it
make vm-ssh         # a shell inside it (make vm-ssh M=arm to pick one)
make vm-test        # recreate the guests, then run each playbook twice
make vm-halt        # stop, keep the disks
make vm-destroy     # delete them
make vm-orphans     # domains left behind by a deleted checkout
```

`make vm-up` with no suffix brings up **the guest whose architecture matches
this host** — `x86` on an x86_64 machine, `arm` on Apple silicon — and only
that one. It is the fastest guest available to you, though not necessarily an
accelerated one: a host without hardware virtualisation interprets its own
architecture too (63 s in the table above). It is also the machine `vagrant
ssh` and `make vm-ssh` reach without being told which.

The other architecture is always emulated, so it never starts by accident:
ask for it by name with `make vm-up-arm` or `make vm-up-x86`.

Once one is up, a shell in it is `make vm-ssh`, and you have passwordless
`sudo` there. It is an ordinary Debian box: install things, break things,
`make vm-destroy` and start again.

`vagrant up` writes `dev/vagrant/hosts.vagrant.kdl`, a complete inventory of
the machines that are running, and rewrites it on every `up`, `halt` and
`destroy`. It is not committed: it names the key path on one developer's disk.
`make vm-test` points a run at it with `--inventory`, so nothing has to be
pasted anywhere.

To limit a run to one machine:

```sh
make vm-test HOSTS=vagrant-arm
```

For `vagrant_escalate_user`, a limit to `vagrant-<m>` becomes that machine's
two hosts in the `vagrant-escalate-user` group, `vagrant-<m>-as-login` and
`vagrant-<m>-as-nohome`.

To drive the machines with `rustible` directly — a dry run, more verbosity, a
playbook of your own — point it at that inventory rather than editing a
tracked file:

```sh
rustible --workspace examples/workspace \
         --inventory dev/vagrant/hosts.vagrant.kdl \
         playbook run vagrant --check -v
```

`make vm-test` **destroys and recreates the guests**, then runs `vagrant`,
`vagrant_login` and `vagrant_escalate_user` twice each, and fails unless each
first run changed something, each second run changed nothing and failed
nothing, and every run recovered exactly the failures its playbook catches on
purpose (`recovered_per_run` in `dev/vagrant/vm-test.sh`). After each run of
`vagrant` it also requires that the 50 MiB file the playbook copied into
`rustible-login`'s home, through the escalation helper, came back byte for
byte to `examples/workspace/out/vm-test/<host>/`, with nothing staged beside
it; the script removes that directory. The second run is the test. A first
run that reports `changed` proves only that the operation did something; an
operation that rewrites a correct file every time also reports `changed`.
Last, `vagrant_login_escalate` runs once and must be refused at launch with
the line naming its `ssh_user`.

The recreate is there because the alternative is a false green. CI always
starts from a freshly created machine; a checkout does not, and a local run
against a guest that converged an hour ago reports `ok` twice and passes
having exercised only the satisfied path — the one path that cannot be wrong.
The first-run assertion is the belt to that braces: if the recreate somehow
does not take, the run fails saying so rather than passing quietly.

Which guests get recreated: the ones named in `HOSTS=`, or else whatever
`vagrant status` reports as running, or else the autostart machine when
nothing is up. So a Linux host that deliberately brought up the emulated `arm`
guest keeps it, rather than having it swapped for `x86`.

While iterating on an op, `make vm-test QUICK=1` skips the recreate and runs
against the guests as they stand. It prints on stderr that what it ran is not
the full test, and it drops the first-run assertion, since a converged guest
is the expected case there. Drop `QUICK=1` before trusting a green.

`make vm-test FRESH=1` is for a caller that has just brought the guests up
itself, which is what CI does so that it can build while the guest boots: it
skips the recreate as `QUICK=1` does, but keeps every assertion, the first-run
one included.

## Troubleshooting

**On Linux it is one architecture at a time.** vagrant-libvirt 0.12.2 names
the box volume in libvirt's storage pool from the box name and version alone,
with no architecture, and `cloud-image/debian-12` publishes amd64 and arm64
under one name and one version. Both machines therefore share one pool volume,
and each machine's disk is a copy-on-write overlay on top of it. So:

```sh
make vm-destroy      # the machine you have
make vm-up-arm       # the one you want
```

`vagrant up` refuses, naming that command, rather than swapping the volume
under a machine that already exists — which would leave it reading the other
architecture's blocks, working until its next `halt` and then not. Switching
costs one local re-upload of ~415 MB; staying on one architecture costs
nothing, and `removing it so the <arch> disk is uploaded` is that re-upload.

**macOS has no such restriction**: the qemu provider gives each machine its
own disk, so both can be up together.

Left unhandled, this bug has no error in it at all: an aarch64 guest handed an
amd64 disk finds no `BOOTAA64.EFI`, sits in UEFI forever, and `vagrant up`
waits for an IP address that never arrives.

**`vagrant up` waits forever for an IP.** On an emulated guest that may simply
be TCG: check the table above, and give it time. If it is the architecture you
did *not* bring up last, see the paragraph above.

**Port already in use.** The machines forward SSH on fixed ports (50022 and
50023) so the inventory can name them. A Vagrant machine left over in another
checkout holds them: `vagrant global-status --prune` finds it, and
`vagrant destroy <id>` releases it.

**A machine is running but Vagrant says `not created`.** The state tying a
libvirt domain to Vagrant lives in `dev/vagrant/.vagrant/`, so deleting a
checkout — or removing a git worktree — before destroying its machines leaves
a domain running that nothing tracks. It keeps its disk and `vagrant destroy`
can no longer see it. `make vm-orphans` lists any and prints the `virsh`
commands to remove them. **Destroy the machines before deleting a checkout.**

**Locale complaints on `vagrant ssh`.** Fixed: the Vagrantfile pins `LC_ALL`
and `LANG` for the connection, because OpenSSH forwards them by default and
the box generates only `C.UTF-8`. If you see them anyway, something is
overriding `config.ssh.extra_args`.
