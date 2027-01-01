# Fleetty

Manage Arch Linux machines over SSH from one terminal. Check hosts, update
packages, reboot, shut down, or run a command. No remote agent required.

## Install or update

Run this in Bash as your normal user:

```bash
curl -fsSL https://raw.githubusercontent.com/kamilomelo/fleetty/main/install.sh | sh
```

The [installer](install.sh) uses `sudo pacman` for missing dependencies,
builds the latest stable release, and adds `~/.local/bin` to your Bash `PATH`
if needed. Run `fleetty` in a new terminal or `~/.local/bin/fleetty` now.

## First run

1. Press **Enter** to choose **Edit inventory** if the file doesn't exist yet.
   Fleetty shows the file path above the menu: `~/.config/fleetty/inventory.toml`
   by default, or `$XDG_CONFIG_HOME/fleetty/inventory.toml` if set.
2. Add one noncritical machine using its IP and SSH username. Save and exit.
3. Choose **Run routines** (now the default), select the group and machine,
   then press **Enter** for read-only checks. Updates require a separate confirmation.

Type to filter, **Space** to toggle, **Enter** to continue, or **Esc** to cancel.
To use another inventory, run `fleetty /path/to/inventory.toml`.

## Inventory

Each `[section]` is a group. Use a quoted IPv4 or IPv6 address as the key
and an SSH username, a list of usernames, or an inline table as the value.
Replace the example addresses and usernames with your own.

```toml
[servers]
"192.0.2.10" = "admin"
"192.0.2.11" = ["admin", "deploy"]
"192.0.2.12" = { users = "admin", fallback_ips = ["2001:db8::12"] }

[_network]
"192.0.2.1" = "admin"

[laptops_]
"192.0.2.20" = { users = "owner", preselect = false }

[-lab]
"192.0.2.30" = "admin"
"192.0.2.31" = { users = "admin", disabled = true }
```

| Setting | Effect |
| --- | --- |
| `users` | One SSH username or a list. For updates, reboots, and shutdowns, choose one account per machine. |
| `fallback_ips` | Alternate addresses for the same machine, tried in order if SSH can't reach the preferred address. Don't list them as separate machines. |
| `preselect = false` | Starts unchecked in the interactive machine list; you can still select it. |
| `disabled = true` | Excludes the whole machine from every run, even if its primary IP also appears in another group. |

- **`[_network]`**: Priority machines update first. If one reboots, Fleetty
  verifies that it came back before continuing.
- **`[laptops_]`**: Personal machines default to no reboot after an update.
- **`[-lab]`**: Optional group. Select it explicitly to include its machines.
  Combine optional and personal as `[-laptops_]`; a machine cannot be both
  priority and personal.

An IP can appear in more than one group, but it gets only one row in the
machine checklist. For reusable group selections, exclusions, and reboot
defaults, see [selection presets](docs/usage.md#selection-presets).

## Before updating

- Keep passwords out of the inventory. Fleetty prompts for credentials at runtime.
- Review SSH fingerprints. **Enter accepts a new or changed key** when prompted.
  If a change is unexpected, type `n` to skip the host.
- Updates require `sudo` and use `pacman` plus `paru` or `yay` when available.
  Review reboot permissions before starting.
- Choose [Update (batch)](docs/usage.md#batch-updates) to update multiple
  machines in parallel with optional interactive AUR review. The live bar
  shows the percentage of machines finished, including flagged ones. Each
  active machine shows its stage, elapsed time, and latest package output.

[Example inventory](inventory.example.toml) · [Usage guide](docs/usage.md)

Licensed under the [MIT License](LICENSE).
