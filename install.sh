#!/bin/sh
# Installs the latest monot release binary at ~/.local/bin/monot, run by the install command in README.md.
# The last line calls the one function, so a download cut short runs nothing.

install_monot() {
    releases=https://github.com/rajnandan1/monot/releases
    bin="$HOME/.local/bin"

    fail() {
        echo "Monot install failed: $1" >&2
        exit 1
    }

    case "$(uname -sm)" in
        "Darwin arm64") asset=monot-aarch64-apple-darwin check="/usr/bin/shasum -a 256 -c" ;;
        "Linux x86_64") asset=monot-x86_64-unknown-linux-musl check="/usr/bin/sha256sum -c" ;;
        "Linux aarch64" | "Linux arm64") asset=monot-aarch64-unknown-linux-musl check="/usr/bin/sha256sum -c" ;;
        *)
            echo "Monot has releases for macOS on Apple silicon and for Linux on x86_64 and arm64. To build from source, see https://github.com/rajnandan1/monot#build-from-source" >&2
            exit 1
            ;;
    esac
    mkdir -p "$bin" || fail "cannot create $bin"
    find "$bin" -maxdepth 1 -name '.monot-install.*' -mmin +10 -exec rm -rf {} +

    to=$(/usr/bin/curl -q -sS --proto =https --max-time 10 -o /dev/null -w '%{redirect_url}' "$releases/latest") ||
        fail "cannot reach $releases/latest"
    case "$to" in
        */releases/tag/v*) version=${to##*/releases/tag/v} ;;
        "") fail "no redirect from $releases/latest" ;;
        *) fail "no release at $releases" ;;
    esac
    echo "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || fail "the tag of the latest release does not parse: $to"

    tmp=$(mktemp -d "$bin/.monot-install.XXXXXX") || fail "cannot create a temporary folder in $bin"
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    cd "$tmp" || fail "cannot enter $tmp"
    /usr/bin/curl -q -fsSL --proto =https --max-time 10 -o "$asset.sha256" "$releases/download/v$version/$asset.sha256" ||
        fail "cannot download $asset.sha256 of v$version"
    /usr/bin/curl -q -fsSL --proto =https --max-time 120 -o "$asset" "$releases/download/v$version/$asset" ||
        fail "cannot download $asset of v$version"
    $check "$asset.sha256" >/dev/null || fail "the download does not match the SHA-256 hash of v$version"
    chmod +x "$asset" || fail "cannot make the download executable"
    [ "$(./"$asset" version)" = "$version" ] || fail "the download does not print its version $version"
    mv -f "$asset" "$bin/monot" || fail "cannot move the binary to $bin/monot"

    echo "Installed monot $version at ~/.local/bin/monot"
    case ":$PATH:" in
        *":$bin:"*) ;;
        *) echo '~/.local/bin is not on your PATH, so Claude Code cannot find monot. Add this line to ~/.zshrc or ~/.bashrc and open a new terminal: export PATH="$HOME/.local/bin:$PATH"' ;;
    esac
}

install_monot
