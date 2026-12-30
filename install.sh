#!/bin/sh
set -eu

install_prerequisites() {
    set --
    command -v curl >/dev/null || set -- "$@" curl
    command -v git >/dev/null || set -- "$@" git
    # Keep working rustup toolchains; Arch's rust package conflicts with rustup.
    if ! command -v cargo >/dev/null || ! command -v rustc >/dev/null; then
        set -- "$@" rust
    fi
    command -v cc >/dev/null || set -- "$@" gcc
    if ! command -v ssh >/dev/null || ! command -v ssh-keygen >/dev/null || ! command -v ssh-keyscan >/dev/null; then
        set -- "$@" openssh
    fi
    if [ "$#" -gt 0 ]; then
        if ! command -v pacman >/dev/null || ! command -v sudo >/dev/null; then
            echo "Missing prerequisites (Arch package names): $*" >&2
            return 1
        fi
        echo "Installing missing prerequisites: $*"
        # The script itself may be on stdin. Keep pacman's confirmation on the terminal.
        sudo pacman -S --needed "$@" </dev/tty
    fi
    for tool in curl git cargo rustc cc ssh ssh-keygen ssh-keyscan; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            echo "Missing $tool after installing prerequisites." >&2
            return 1
        fi
    done
}

configure_path() {
    case "${SHELL:-sh}" in
        bash|*/bash) rc=$HOME/.bashrc ;;
        zsh|*/zsh) rc=${ZDOTDIR:-$HOME}/.zshrc ;;
        fish|*/fish)
            fish -c 'fish_add_path --append "$HOME/.local/bin"'
            return
            ;;
        *) rc=$HOME/.profile ;;
    esac
    if [ ! -f "$rc" ] || ! grep -Fqx '    *) export PATH="$PATH:$HOME/.local/bin" ;;' "$rc"; then
        cat >>"$rc" <<'EOF'

# Fleetty: user-installed programs
case ":$PATH:" in
    *":$HOME/.local/bin:"*) ;;
    *) export PATH="$PATH:$HOME/.local/bin" ;;
esac
EOF
        echo "Added ~/.local/bin to PATH in $rc"
    fi
}

install_fleetty() {
    install_prerequisites
    repo=https://github.com/kamilomelo/fleetty.git
    tags=$(git ls-remote --tags --refs --sort=-version:refname "$repo" 'v*')
    tag=$(printf '%s\n' "$tags" | sed -nE 's|^.*refs/tags/(v[0-9]+\.[0-9]+\.[0-9]+)$|\1|p' | head -n 1)
    if [ -z "$tag" ]; then
        echo "No stable Fleetty tag found." >&2
        return 1
    fi

    root=${HOME:?HOME is required}/.local
    echo "Installing Fleetty $tag into $root/bin"
    PATH="$PATH:$root/bin" cargo install --locked --git "$repo" --tag "$tag" --root "$root" fleetty
    case ":$PATH:" in
        *":$root/bin:"*) echo "Run: fleetty" ;;
        *) configure_path
           echo "Run now: \"$root/bin/fleetty\""
           echo "In a new shell: fleetty" ;;
    esac
}

install_fleetty
