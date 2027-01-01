#!/bin/sh
# Installs hsn, the Hesson command, on macOS and Linux:
#
#   curl -fsSL https://clayhill.github.io/hesson/install.sh | sh
#
# It goes to ~/.hesson/bin. HESSON_HOME changes the directory and HESSON_VERSION the version,
# for example HESSON_VERSION=v0.1.0.
set -eu

fail() {
  echo "error: $1" >&2
  exit 1
}

# In a function, so that nothing runs when only half of this file arrives
main() {
  home="${HESSON_HOME:-$HOME/.hesson}"
  version="${HESSON_VERSION:-latest}"
  site="${HESSON_RELEASES:-https://github.com/clayhill/hesson/releases}"

  case "$(uname -s)" in
    Darwin) system=apple-darwin ;;
    Linux) system=unknown-linux-musl ;;
    *) fail "there is no hsn for $(uname -s) yet; with Rust you can build it: cargo install --git https://github.com/clayhill/hesson hesson-cli" ;;
  esac
  case "$(uname -m)" in
    arm64 | aarch64) arch=aarch64 ;;
    x86_64 | amd64) arch=x86_64 ;;
    *) fail "there is no hsn for $(uname -m) processors yet; with Rust you can build it: cargo install --git https://github.com/clayhill/hesson hesson-cli" ;;
  esac
  # A terminal that is translated by Rosetta says x86_64
  if [ "$system" = apple-darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
    arch=aarch64
  fi

  file="hsn-$arch-$system.tar.gz"
  if [ "$version" = latest ]; then
    from="$site/latest/download"
  else
    from="$site/download/$version"
  fi

  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  echo "Downloading $from/$file"
  fetch "$from/$file" "$tmp/$file" || fail "the download failed; with Rust you can build hsn yourself: cargo install --git https://github.com/clayhill/hesson hesson-cli"
  fetch "$from/SHA256SUMS" "$tmp/SHA256SUMS" || fail "the list of checksums could not be downloaded"

  want="$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")"
  if command -v sha256sum >/dev/null 2>&1; then
    got="$(sha256sum "$tmp/$file" | cut -d ' ' -f 1)"
  elif command -v shasum >/dev/null 2>&1; then
    got="$(shasum -a 256 "$tmp/$file" | cut -d ' ' -f 1)"
  else
    fail "neither sha256sum nor shasum is there to check the download"
  fi
  if [ -z "$want" ] || [ "$want" != "$got" ]; then
    fail "the download is damaged: its checksum is $got, not ${want:-in the list}"
  fi

  tar -xzf "$tmp/$file" -C "$tmp" hsn
  mkdir -p "$home/bin"
  # In two steps, because an hsn that is running cannot be overwritten
  cp "$tmp/hsn" "$home/bin/hsn.new"
  chmod 755 "$home/bin/hsn.new"
  mv -f "$home/bin/hsn.new" "$home/bin/hsn"
  echo "Installed $("$home/bin/hsn" --version) in $home/bin"

  case ":$PATH:" in
    *":$home/bin:"*) ;;
    *)
      case "${SHELL:-}" in
        */zsh) rc="$HOME/.zshrc" ;;
        */bash) if [ "$system" = apple-darwin ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi ;;
        *) rc="" ;;
      esac
      echo
      if [ "${SHELL##*/}" = fish ]; then
        echo "To use it from any directory, run this once:"
        echo "  fish_add_path $home/bin"
      else
        echo "To use it from any directory, add this line to ${rc:-the settings of your shell} and open a new terminal:"
        echo "  export PATH=\"$home/bin:\$PATH\""
      fi
      echo
      ;;
  esac

  # Rust is needed to build programs. Standard input is this script, so ask the terminal.
  if (: </dev/tty) 2>/dev/null; then
    "$home/bin/hsn" setup </dev/tty
  else
    "$home/bin/hsn" setup </dev/null || true
  fi
}

fetch() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    fail "this needs curl or wget"
  fi
}

main
