# Using Fleetty

Fleetty is interactive and Linux/Unix-terminal oriented. It runs OpenSSH locally;
remote machines need SSH, Arch Linux, `pacman`, and (for updates, reboots, or shutdowns)
working `sudo`. An AUR helper is optional. It manages only IPs in your inventory.

## Inventory and selection

Run `fleetty` and choose **Edit inventory**, or edit
`~/.config/fleetty/inventory.toml` yourself. If `XDG_CONFIG_HOME` is set, the
path is `$XDG_CONFIG_HOME/fleetty/inventory.toml`. You can pass another path as
the only CLI argument. See [inventory.example.toml](../inventory.example.toml).

```toml
[pcs]
"192.0.2.10" = "user"
"192.0.2.20" = { fallback_ips = ["192.0.2.21", "2001:db8::20"], users = ["admin", "user"] }
"192.0.2.30" = { fallback_ips = ["192.0.2.31"], users = "user", disabled = true }

[servers]
"203.0.113.10" = ["admin", "deploy"]
"203.0.113.11" = { users = "admin", disabled = true }

[_network]
"192.0.2.1" = "admin"

[-optional]
"198.51.100.10" = "admin"
```

- Quote IPv4/IPv6 addresses: dots otherwise become nested TOML keys. Spaces
  around `=` are fine. Use a username array for multiple accounts on one machine.
- For multiple NICs on one machine, put the preferred IP in the key and one or
  more other IPs in the ordered `fallback_ips` list. `users` accepts a username
  or an array of usernames. Fleetty treats the addresses as one machine, uses
  the same selected account and credentials on fallback, and does not run an
  action twice. It tries the preferred IP first and the fallbacks in order;
  after a successful connection it tries that working IP first. It switches
  IPs only after SSH is unreachable; an authentication failure or changed host
  key stops the attempt instead. Reboot verification can switch IPs if the
  previously used NIC stays down. Do not
  list a fallback as another machine's primary IP or fallback IP. Existing
  single-IP entries need no changes. Keep the inline table on one line in TOML.
- To retain a machine without contacting it, use `disabled = true` in its
  inline table. It applies to the **whole machine**: every account, the primary
  IP, and all fallback IPs are omitted from **all**, explicit group and
  individual selection, checks, updates, reboots, shutdowns, and commands.
  Unlike a group starting with `-`, you cannot opt in during a run. If the
  same primary IP appears in several groups, `disabled = true` in **any** of
  them disables it everywhere. A group containing only disabled machines does
  not appear in selection. An inventory with no enabled machines stops before
  selection or SSH with an error. For one IP and no fallbacks, use
  `{ users = "admin", disabled = true }`; for multiple accounts, `users` can
  be an array. `disabled = false` or omission means enabled. Use TOML booleans
  (`true`/`false`), not strings such as `"yes"`. Disabled entries are still
  parsed and validated, including their IPs and usernames.
- Check groups, then review the machines in those groups. Each primary IP appears
  once, with only accounts from checked groups. Unchecking an IP skips all its
  accounts for this run. Before entering the shared password, choose one or
  all accounts for each IP with multiple usernames when checking or running
  commands. Updates, reboots, and shutdowns require exactly one account per IP. A check
  of both accounts may ask again which passing account to use for an update.
- Set `{ users = "admin", preselect = false }` to leave a machine unchecked
  when its group is chosen. `preselect = true` or omitting the field uses the
  normal default. An unchecked machine is still visible and can be checked
  with **Space**. This setting applies to the whole IP: `false` in any group
  wins. It only affects the interactive machine checklist. It does not
  override `disabled = true`, optional-group rules, or preset exclusions.
- A group beginning with `_` is **priority**: its machines run first, in numeric
  IP order. Other machines follow in numeric order. Priority applies to the
  entire IP, even when an account also belongs to a normal group. `[mgt]` alone
  is not special; use `[_mgt]` if you want priority behavior.
- A group ending with `_`, such as `[laptops_]`, marks **personal**
  machines. Personal machines default to staying on after updates. The marker
  applies to the entire IP, including accounts in
  other groups. An IP cannot be both personal (trailing `_`) and priority
  (leading `_`); Fleetty rejects that inventory. Personal and optional (`-`)
  may be combined across groups (or as `[-laptops_]`); excluded machines are
  not offered a reboot choice unless included in the run.
  Checks and custom commands do not automatically reboot machines.
- A group beginning with `-`, such as `[-optional]`, appears after regular groups.
  If a machine also belongs to an optional group, it starts unchecked unless you
  select one of its optional groups. You can still check it individually. Use `-` rather
  than `~` because TOML accepts
  `[-optional]` without quotes; `~` would require `["~optional"]`.
- Do not put passwords, private keys, or key paths in the inventory.

Type to filter, **↑/↓** to move, **Space** to toggle, **Enter** to accept or
**Esc** to cancel. Numeric searches match consecutive digits. **←** clears all
checks; **→** replaces the selection with all matching rows, including optional
groups if visible. Filtering alone keeps hidden rows checked. Review the final
targets before confirming. `NO_COLOR=1` disables colors.

With redirected input or output, or `TERM=dumb`, Fleetty keeps the numbered
menus (all, one group, or individual accounts). **All** excludes optional IPs
unless you opt in. The numbered update flow asks about personal machines only.

## Selection presets

To start with saved selections, create `inventory.presets.toml` next to
`inventory.toml` (for `work.toml`, use `work.presets.toml`). Example for the
inventory above:

```toml
[office]
groups = ["pcs", "servers"]
exclude = ["192.0.2.10"]
reboot = ["203.0.113.10"]

[desktops]
groups = ["pcs"]
reboot = []
```

Pick a preset or **No preset** at startup. Without a presets file, Fleetty goes
straight to group selection. Presets apply only to interactive checklists.
`groups` uses exact inventory names including markers. `exclude` leaves those
primary IPs unchecked. Use enabled primary IPs in both address lists; Fleetty
rejects stale addresses and fallback IPs. `reboot` prechecks only the listed non-priority IPs for
update reboots, including any listed personal machines. `[]` leaves all such
boxes empty. Omit `reboot` to precheck regular machines and leave personal
machines unchecked. Priority machines always reboot if packages change.
These defaults are editable for each run. They never add machines outside the
selected groups or affect the separate **Reboot** routine.

## SSH and passwords

Fleetty calls `ssh -l <username> <ip>`. OpenSSH applies configuration for the
**IP**, not a host alias. For a
host-specific identity, put the key path in `~/.ssh/config`:

```sshconfig
Host 203.0.113.10
    User admin
    IdentityFile ~/.ssh/id_vps
    IdentitiesOnly yes
```

Test `ssh 203.0.113.10` before running Fleetty. For an encrypted private key,
use `ssh-add ~/.ssh/id_vps` in the terminal where you will run Fleetty. If no
agent is available, first run `eval "$(ssh-agent -s)"`. Fleetty cannot answer
**key-passphrase** prompts; an account password cannot replace a key on a
public-key-only server.

Without a dedicated known-hosts file, Fleetty uses your normal OpenSSH host-key
settings. When OpenSSH asks to verify a new machine, Fleetty shows the fingerprint.
Press Enter or type `y` or `yes` (any case) to let OpenSSH save that key
and continue. Approval applies only to the displayed fingerprint. Type `n`
or `no` to skip the host. No fingerprint entry or export is required.

If OpenSSH reports a changed key during the initial connection, Fleetty can
repair a supported entry in the inventory or default personal `known_hosts`
file. Fleetty warns you and shows the new fingerprint. If the change is
unexpected, check the host console before approving it. Press Enter to replace
only the stale entry and retry with strict checking. Fleetty saves the
replacement only if it matches the displayed fingerprint. Type `n` to skip the
host. Timeouts and password failures never trigger key replacement.

For unattended repair, provisioning can put trusted OpenSSH public-key
records in `inventory.verified-host-keys` beside `inventory.toml`
(`work.verified-host-keys` for `work.toml`). Fleetty only uses a record that
matches both the reported address and fingerprint. Automatic repair supports
literal inventory IPs, including non-default ports and hashed entries. For a
connection that uses a jump host, supply the verified public key in the export
if the address cannot be reached directly. Fleetty leaves system-wide trust
files, certificate authorities, and revoked keys alone.

Fleetty always asks for a shared SSH/sudo password at the start of a run, even
when SSH uses keys. You enter it twice; if the entries differ, Fleetty asks
again before connecting to any hosts. This catches mistypes, not a password
entered incorrectly both times. If SSH rejects it and the server permits
password login, Fleetty offers one alternate password for that account. Before an update or
reboot or shutdown, it checks sudo: it first tries that account's SSH credential and
offers one separate sudo password if rejected. Passwordless sudo also works.
The check resets sudo's cached authentication, so sudo may ask again during a
long update or AUR installation.

Passwords are not saved in the inventory, command arguments, or environment.
Fleetty holds them for the run and supplies them through an owner-only local
socket for SSH or through the SSH session's stdin for sudo. A process running
as your local user, or a compromised remote machine receiving a password, can
still access it. A shared password increases the impact if one host is
compromised.

### Bulk enrollment

For new machines, export the verified **public** host keys from provisioning
in OpenSSH `known_hosts` format: `IP key-type public-key`. Use `[IP]:port` for
non-default ports. Then run:

```sh
fleetty --import-host-keys /path/to/verified-known-hosts inventory.toml
```

Replace `/path/to/verified-known-hosts` with the path to your actual export.
Omit the inventory argument to use the default inventory. The command
validates keys locally, imports only enabled inventory IPs and their fallback
addresses, and makes no SSH connections. It adds entries to the inventory's
`.known_hosts` file if present, or to `~/.ssh/known_hosts` otherwise. Existing
literal entries are skipped; no keys are removed. If your SSH configuration
uses a different personal `UserKnownHostsFile`, put your verified export in the
inventory's `.known_hosts` file instead.

For planned rotation with your normal OpenSSH settings, keep the old key
available while the server introduces the new one. OpenSSH's `UpdateHostKeys`
can learn the new key over an already-authenticated connection. Fleetty honors
your OpenSSH setting for normal connections; a dedicated inventory file is
updated explicitly through your trusted import or provisioning process.

### Inventory known hosts

To use a separate trust store, put `inventory.known_hosts` beside
`inventory.toml` (for `work.toml`, use `work.known_hosts`). Seed it with
OpenSSH-format entries for verified host keys or your SSH host CA. You can
reuse entries you already verified in `~/.ssh/known_hosts`. For a larger fleet,
put a trusted bulk export in this file.

When the file exists, Fleetty uses it in place of your personal known-hosts
files. System-wide OpenSSH trust settings still apply. Fleetty requires a
trusted key and updates this file only through an import or a verified repair.
If a key is missing, use a trusted export to add it. Without this file, Fleetty
uses your usual OpenSSH settings.

## What each routine does

Kartouche prints a banner and, outside batch mode, append-only host steps with
sequential counters. It adds blank lines around complete blocks and waits one second after
each completed block on a terminal, not after each host step. No delay is added
to interactive pacman/AUR prompts. Reboot and shutdown requests are still dispatched
together after preflight. Set `PAUSE_SECONDS` in `src/kartouche.rs` to change the
pause (`0` disables it); redirected output never pauses.

1. **Check, then optionally update** is the default routine. Press Enter at
   **Start read-only checks [Y/n]** to accept or type `n` to stop. It runs
   read-only SSH checks for each
   selected account: hostname, clock (within two minutes of this computer),
   pacman lock, boot ID, and AUR helper. Failed accounts are excluded. After
   showing results, Fleetty asks which account to use if a passing IP has
   multiple accounts, then asks whether to update. Answer **No** for a
   check-only run.
2. **Update** checks the lock, clock, and boot ID again, then runs
   `sudo pacman -Syu` and `paru -Sua` or `yay -Sua` with live terminal output.
   Fleetty sets the remote terminal to your local viewport size before the
   interactive update starts; resizing the window mid-update is not synchronized.
   `paru` takes precedence. With neither helper, Fleetty asks before a
   pacman-only update. AUR review remains interactive; Fleetty does not keep
   sudo authenticated in the background and clears its timestamp before AUR,
   so a later sudo action may request your password again. If pacman or AUR
   fails, Fleetty does **not** reboot: you can retry, repair interactively,
   skip, leave the host on, or explicitly request shutdown.
3. After a successful update, Fleetty compares `pacman -Q` before and after.
   No package changes means **no reboot**. Otherwise it requests a reboot and
   requires a different boot ID on reconnection. It waits up to five minutes
   for each priority machine before continuing; an unconfirmed priority
   reboot skips remaining updates. Normal machines proceed to the next update
   immediately, then their reboots are checked in parallel at the end. Even
   after five minutes, a machine reachable at final verification can still
   be confirmed. For machines where reboot was not allowed, packages
   are updated but the machine stays on; results say **updated; reboot pending**
   and warn that a manual reboot is still needed. Reboot verification does not
   check services or applications.
4. **Reboot** confirms twice, checks connectivity and sudo, records each boot ID,
   then sends `sudo reboot` requests to at most eight machines at a time. It
   verifies a different boot ID and working SSH within five minutes per machine;
   a request that disconnects SSH is not counted as success until verified.
   An unconfirmed reboot is a failure. Personal-machine update reboot choices
   do not restrict this separate, explicitly confirmed routine. Priority
   ordering does not make reboot requests sequential.
5. **Shutdown** confirms twice, checks connectivity and sudo, then dispatches
   `sudo shutdown -h now` to at most eight machines at a time. A successful
   command means the request was sent, **not** that power-off was verified.
   Priority ordering does not make shutdown sequential.
6. **Run command** executes the entered shell command sequentially on each
   selected account, as its SSH user. It does not elevate with sudo for you;
   use only commands you trust.

### Batch updates

Choose **Update (batch)**, or press **Enter** at **Update mode** after
interactive read-only checks to accept **2. Batch — parallel updates**.
Pick the worker count (default: three, limited by selected regular
hosts) and review reboot permissions. At **Start batch update [Y/n]**, press
**Enter** to proceed or type `n` to cancel. Priority machines
run first and must pass, including any reboot verification, before regular
machines start. Workers take the next machine as they finish.

The live bar counts finished machines, including flagged ones. Each active
machine shows its current stage, elapsed time in that stage, and the latest
line received from pacman or the automatic AUR helper. Package tools can
buffer output or stay quiet between steps. The display pauses during
foreground AUR review. Small terminals and redirected runs use plain logs.

- Official packages use `pacman -Syu --noconfirm`. Fleetty checks the package
  lock and clock first. Unknown or changed SSH keys, clock repairs, and
  rejected credentials go to review without prompting in the background.
- AUR option **2**, the default, skips Paru/Yay build-file review and accepts
  default answers. Enable the batch only if you trust those packages and their
  updates. AUR receives no password or Fleetty sudo timestamp; automatic
  installs requiring elevation need existing noninteractive sudo permission.
  If the helper can't proceed, review the host interactively.
- AUR option **1** makes one review available in the foreground at a time.
  Background workers can continue official updates during the review. Decline
  a review to leave that host on and flag it. A host with foreign packages
  but no AUR helper also stays on for review.
- Fleetty reuses the run's SSH and sudo credentials for its own commands.
  Package commands have no short probe deadline; SSH keepalives detect a lost
  connection. Interrupted updates are marked **outcome unknown** and are not
  retried automatically. A machine reboots only after successful updates,
  a change in installed packages, and approval to reboot.

### Clock recovery

During interactive checks and update preflight, a clock difference over two
minutes triggers time-sync recovery. Fleetty checks this computer's clock
first. If local time sync is off and supported, Fleetty offers to enable it.
Local `sudo` may ask for your computer's password. Fleetty waits for local
synchronization, then rechecks the host's clock.

If the host still has clock skew and its time service is disabled, Fleetty
offers to enable it using the usual remote sudo credentials. Fleetty waits
for running time services without restarting them. Before changing either
machine, Fleetty shows the proposed command and where it will run. Press
**Enter** to approve or type `n` to skip.

Fleetty rechecks the actual clock every five seconds for up to one minute. If
skew stays above two minutes, or recovery is declined or unavailable, the host is
flagged and skipped. A passing recheck restores eligibility; it doesn't bypass
update confirmation. Noninteractive runs report clock skew without attempting
recovery.

## Results and safety

- Final results use kartouche's summary rail: `✓` means done (including no
  package changes), `○` means skipped, unreachable, or a shutdown request not
  verified (also updated personal machines with a reboot pending), and `✗`
  means failed or unknown shutdown outcome. The label gives
  the exact status. The footer counts unreachable and unverified requests in
  kartouche's broader **skipped** category; they remain distinct in the labels.
  The preceding step run ends with a non-success marker whenever any host needs
  review, but that marker does not change the exit status described below.
- Noninteractive SSH checks, reboot requests, and shutdown requests have a 30-second deadline
  and a 16 KiB output limit per stream. Interactive updates and custom commands
  have no automatic deadline, since AUR builds and user commands may take a
  long time; they still require supervision.
- For a single-IP machine, connection failures are tried up to three times;
  with fallback IPs, Fleetty tries each address in order and retries the last
  address up to three times. Authentication and host-key failures are not
  retried. An **unreachable** host is shown in red with a
  yellow warning, but does not by itself cause a nonzero exit status: it may
  have been intentionally shut down.
- **Skipped** hosts (such as a declined pacman-only update) produce warnings.
  Choosing to leave a machine on after an update failure now flags it as
  **failed** while continuing to other hosts. Failed operations and unknown
  shutdown outcomes cause an error exit. Review per-host results; results are
  not persisted.
- The preflight is not a health check. Your local clock must be correct; fix
  mirrors, keyrings, or broken AUR builds manually if needed. Do not sync
  pacman databases without completing a full system upgrade.
- AUR builds run code as the SSH user. Fleetty clears *its* sudo timestamp
  before the AUR stage, but a helper can invoke sudo later and recreate one.
  Do not run untrusted AUR builds with privileged sudo access; consider a
  restricted sudo policy or a dedicated build account.
- Updates, reboots, and shutdowns are not transactional. After interruption,
  inspect affected hosts before running a routine again. `NO_COLOR=1` disables
  terminal colors; redirected output is plain.

## Project map

- `src/main.rs` — CLI entry point; `src/routines.rs` — routine orchestration and reboot checks.
- `src/inventory.rs` and `src/ui.rs` — inventory, selection, and terminal menus.
- `src/ssh.rs` and `src/auth.rs` — SSH checks, credentials, and local askpass socket.
- `src/update.rs`, `src/aur.rs`, and `src/results.rs` — updates, AUR choices, and outcomes.
- `src/batch.rs` and `src/batch/progress.rs` — parallel updates and live terminal progress.
- `src/kartouche.rs` — locally copied [kartouche](https://github.com/kamilomelo/kartouche)
  Rust template (MIT, [v4 source](https://github.com/kamilomelo/kartouche/blob/40cea4fe3cb120c0a084668c10c5cc6f0df0633b/rust/kartouche.rs));
  prints the gray banner, append-only host steps, and results summary rail,
  including its own spacing and terminal-only pause.
  Follow kartouche's
  [update guide](https://github.com/kamilomelo/kartouche/blob/main/UPDATING.md)
  when refreshing this local copy.
- `inventory.example.toml` — minimal example; `tests/` — local tests.

Run checks with `cargo fmt --check`, `cargo test --locked`, and
`cargo clippy --all-targets --locked -- -D warnings`.
