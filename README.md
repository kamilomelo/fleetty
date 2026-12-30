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

1. Choose **Edit inventory** to open `~/.config/fleetty/inventory.toml`.
2. Add one noncritical machine using its IP and SSH username. Save and exit.

   ```toml
   [servers]
   "192.0.2.10" = "admin"
   ```

3. Choose **Run routines**, select the group and machine, then press **Enter**
   for read-only checks. Updates require a separate confirmation.

Type to filter, **Space** to toggle, **Enter** to continue, or **Esc** to cancel.
To use another inventory, run `fleetty /path/to/inventory.toml`.

## Before updating

- Keep passwords out of the inventory. Fleetty prompts for credentials at runtime.
- Review SSH fingerprints. **Enter accepts a new or changed key** when prompted.
  If a change is unexpected, type `n` to skip the host.
- Updates require `sudo` and run interactively with `pacman` and, if available,
  `paru` or `yay`. Review reboot permissions before starting.

[Example inventory](inventory.example.toml) · [Selection presets](docs/usage.md#selection-presets) · [Usage guide](docs/usage.md) · [MIT License](LICENSE)
