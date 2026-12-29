#!/bin/sh
set -eu

install_fleetty() {
    for tool in git cargo rustc cc ssh ssh-keygen ssh-keyscan; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            echo "Missing $tool. On Arch Linux: sudo pacman -S --needed git rust gcc openssh" >&2
            return 1
        fi
    done

    repo=https://github.com/kamilomelo/fleetty.git
    tags=$(git ls-remote --tags --refs --sort=-version:refname "$repo" 'v*')
    tag=$(printf '%s\n' "$tags" | sed -nE 's|^.*refs/tags/(v[0-9]+\.[0-9]+\.[0-9]+)$|\1|p' | head -n 1)
    if [ -z "$tag" ]; then
        echo "No stable Fleetty tag found." >&2
        return 1
    fi

    root=${HOME:?HOME is required}/.local
    echo "Installing Fleetty $tag into $root/bin"
    cargo install --locked --git "$repo" --tag "$tag" --root "$root" fleetty
    case ":$PATH:" in
        *":$root/bin:"*) echo "Run: fleetty" ;;
        *) echo "Run: \"$root/bin/fleetty\""
           echo 'To add it to PATH: export PATH="$HOME/.local/bin:$PATH"' ;;
    esac
}

install_fleetty
