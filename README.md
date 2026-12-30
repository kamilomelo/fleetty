# Fleetty

Fleetty is a terminal app for maintaining a small fleet of Arch Linux machines over SSH.
It uses your local OpenSSH configuration and installs nothing on remote hosts.
**Try it on a noncritical machine first.**

## Get started

### Install or update

On Arch Linux, paste this into Bash or Zsh as your normal user to install or
update Fleetty:

```sh
(command -v curl >/dev/null || sudo pacman -S --needed curl) &&
  curl -fsSL https://raw.githubusercontent.com/kamilomelo/fleetty/main/install.sh | sh &&
  { command -v fleetty >/dev/null || export PATH="$PATH:$HOME/.local/bin"; }
```

Run `fleetty` in the same terminal. The command installs `curl` if needed,
then the installer uses `sudo pacman -S --needed` for missing prerequisites
(`git`, `rust`, `gcc`, `openssh`). Confirm the package transaction if prompted.
Fleetty itself is installed as your user.

If you already have `curl`, the shorter form works in a new terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/kamilomelo/fleetty/main/install.sh | sh
```

The [installer](install.sh) builds the latest stable `vX.Y.Z` tag with Cargo
and its locked dependencies. It installs `~/.local/bin/fleetty` and leaves your
inventory and SSH configuration untouched. To review the script first, download
it with `curl -fsSLO https://raw.githubusercontent.com/kamilomelo/fleetty/main/install.sh`,
inspect `install.sh`, then run `sh install.sh`.

If `~/.local/bin` is missing from `PATH`, the installer adds it for future
shells (`~/.bashrc`, Zsh's `.zshrc`, `fish_add_path`, or `~/.profile` for
other shells). Run `fleetty` in a new terminal, or `~/.local/bin/fleetty`
immediately in this one.

### Build from a checkout

To build directly from the repository on Arch:

```sh
sudo pacman -S --needed git rust gcc openssh
git clone https://github.com/kamilomelo/fleetty.git
cd fleetty
cargo install --path . --root "$HOME/.local" --locked
"$HOME/.local/bin/fleetty"
```

Add `--offline` if dependencies are cached; use `--force` when reinstalling
after a code change.

### First run

The menu can create and edit
`~/.config/fleetty/inventory.toml` (or `$XDG_CONFIG_HOME/fleetty/inventory.toml`).
You can also run `fleetty /path/to/inventory.toml` to skip the home menu.

For recovery, restore your real inventory from a private backup or rebuild it
using `inventory.example.toml`. Restore or reissue the SSH credentials needed
for your hosts, and restore or reverify their host keys. The example inventory
does not contain your fleet's addresses or accounts. To use **Edit inventory**,
set `VISUAL` or `EDITOR` to an installed editor, or install `nano` or `vi`.

## Inventory

Quote IP addresses; `users` and simple-entry values are SSH usernames,
**never passwords**:

```toml
[servers]
"192.0.2.10" = "admin"
"192.0.2.11" = ["admin", "deploy"] # Two accounts on one machine
"192.0.2.13" = { users = "admin", disabled = true } # Retained, never contacted

[_core]
"192.0.2.12" = "admin" # Priority: update first, confirm reboot before continuing

[laptops_]
"192.0.2.20" = { fallback_ips = ["192.0.2.21", "2001:db8::20"], users = ["user", "admin"] }
"192.0.2.30" = { fallback_ips = ["192.0.2.31"], users = "user", disabled = true }

[-optional]
"198.51.100.10" = "admin" # Excluded from "all" unless you opt in

[-guest_]
"198.51.100.20" = "user" # Optional AND personal
```

Fleetty sorts priority IPs first, then by numeric IP. Group markers apply to
the **whole IP**, even if another account belongs to a different group:

- **Leading `_`** (for example, `[_core]`): priority during updates. Update
  these machines first and verify each reboot before continuing.
- **Leading `-`** (for example, `[-optional]`): optional. Select the group
  explicitly or check the machine when it also appears in another group.
- **Trailing `_`** (for example, `[laptops_]`): personal machine. Before updates,
  personal machines start unchecked for reboot unless a preset includes them.
  Without permission, an updated machine
  stays on and is reported as **reboot pending**. `[-guest_]` combines optional
  and personal; an IP cannot be both priority and personal.

Use `[pc_]`, not `[*pc]` (invalid TOML) or `["*pc"]` (no longer a marker).
For a machine with multiple NICs, use its preferred IP as the key and list
additional IPs in `fallback_ips`, in order. Fleetty treats them as **one
machine**: it tries another IP only when SSH cannot reach the current one,
using the same selected account and credentials. It also tries alternate IPs
when verifying a reboot. Authentication and host-key failures do not trigger
fallback. Do not list those fallback IPs as separate machines.
Use `disabled = true` to keep a machine in the inventory but remove **all** its
accounts and addresses from every selection and action. `disabled = false` or
omitting it leaves the machine enabled. This also works without fallback IPs
using `{ users = "admin", disabled = true }`; `"yes"` is not a TOML boolean.

## Choose machines

Check one or more groups, then uncheck any machines to skip. Type to filter,
use **↑/↓** to move, **Space** to toggle `[x]` / `[ ]`, **Enter** to continue,
or **Esc** to cancel. Filtering keeps selections outside the current view.
Each primary IP appears once. Updates, reboots, and shutdowns use **one account
per machine**; checks and commands can use one or all eligible accounts.

For updates, review which machines may reboot if packages change. Priority
machines always follow the priority reboot policy. Set
`{ users = "admin", preselect = false }` in the inventory to start a machine
unchecked while keeping it selectable. You can also prefill the checklists
with [named presets](docs/usage.md#selection-presets) in `inventory.presets.toml`.
The picker is built into Fleetty. Redirected streams and `TERM=dumb` keep the
numbered prompts.

## Routines

- **Check, then optionally update:** Press Enter at the routine menu to choose
  read-only checks, then Enter at **Start read-only checks** to accept. Only
  passing machines are eligible for an update, which needs a separate
  confirmation that defaults to **No**.
- **Update:** Run pacman and an available AUR helper interactively; reboot only
   if allowed and installed packages change. Confirm priority reboots immediately and other
  reboots after the updates finish.
- **Reboot:** Confirm twice, send concurrent reboot requests, then verify each
  machine's boot ID changed and SSH returned.
- **Shutdown:** Confirm twice, then send concurrent shutdown requests.
- **Run command:** Execute your command as the SSH user on selected accounts.

Fleetty uses your normal OpenSSH host-key settings unless you provide a
[dedicated known-hosts file](docs/usage.md#inventory-known-hosts) beside your
inventory. When OpenSSH asks about a new machine, review the fingerprint and
press Enter to save the key. If a key changes, Fleetty warns you and asks
before replacing the affected entry and retrying. Both prompts default to
Yes. Type `n` to skip the host.
You can also [import verified keys in bulk](docs/usage.md#bulk-enrollment).
Before contacting hosts, Fleetty asks you to
enter and confirm a shared password. SSH and sudo can prompt for account-specific
alternatives if it is rejected. For encrypted SSH keys, unlock them with
`ssh-add` before starting Fleetty.
See [usage, SSH setup, outcomes, and safety notes](docs/usage.md).

## Project layout

```text
fleetty/
├── src/
│   ├── main.rs             CLI entry point
│   ├── inventory.rs        Inventory parsing and host ordering
│   ├── picker.rs           Interactive checklists and presets
│   ├── routines.rs         Routine orchestration and reboot verification
│   ├── ssh.rs              SSH connections and checks
│   ├── update.rs           Interactive package updates
│   └── kartouche.rs        Copied terminal-rendering template
├── inventory.example.toml  Example inventory
├── docs/usage.md           Detailed usage and safety notes
└── tests/                 CLI integration tests
```

## Development

From the repository, run `cargo fmt --all --check`, `cargo test --locked`, and
`cargo clippy --locked --all-targets -- -D warnings`. Add `--offline` to Cargo
commands when dependencies are already cached. Tests use local fixtures; they
do not contact inventory hosts.

## License

Licensed under the [MIT License](LICENSE). © 2026 Kamilo Melo.
