#!/usr/bin/env bash
# Serika Code installer for Linux & macOS
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/serika-dev/serika-code/main/install.sh | bash
#   ./install.sh [--from-source] [--prefix ~/.local] [--version v0.1.0] [--desktop | --no-desktop]
#
# Installs the `serika` command line into <prefix>/bin (~/.local/bin). On macOS it also offers
# the desktop app (Serika Code.app, from the release .dmg) and copies it to /Applications, or
# ~/Applications when /Applications is not writable. Installed this way, macOS does not ask
# before the first start. Without a terminal to ask in, pass --desktop (or SERIKA_DESKTOP=1).
# Runs with the bash 3.2 that macOS ships.
set -euo pipefail

REPO="${SERIKA_REPO:-serika-dev/serika-code}"
PREFIX="${SERIKA_PREFIX:-$HOME/.local}"
VERSION="${SERIKA_VERSION:-latest}"
DESKTOP="${SERIKA_DESKTOP:-ask}"
FROM_SOURCE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --from-source)
      FROM_SOURCE=1
      shift
      ;;
    --prefix)
      PREFIX="$2"
      shift 2
      ;;
    --version)
      VERSION="$2"
      shift 2
      ;;
    --desktop)
      DESKTOP=1
      shift
      ;;
    --no-desktop)
      DESKTOP=0
      shift
      ;;
    -h|--help)
      echo "Serika Code installer"
      echo "  --from-source       Compile from source with cargo"
      echo "  --prefix <dir>      Install prefix (default: ~/.local)"
      echo "  --version <tag>     Release tag (default: latest)"
      echo "  --desktop           macOS: also install Serika Code.app without asking"
      echo "  --no-desktop        Only the command line"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Linux)
    case "$ARCH" in
      x86_64|amd64) TARGET="x86_64-unknown-linux-gnu" ;;
      *) echo "Unsupported Linux architecture: $ARCH (use --from-source)" >&2; FROM_SOURCE=1 ;;
    esac
    ;;
  Darwin)
    case "$ARCH" in
      arm64|aarch64) TARGET="aarch64-apple-darwin" ;;
      x86_64) TARGET="x86_64-apple-darwin" ;;
      *) echo "Unsupported macOS architecture: $ARCH" >&2; exit 1 ;;
    esac
    ;;
  *)
    echo "Unsupported OS: $OS (on Windows, run: powershell -ExecutionPolicy Bypass -File install.ps1)" >&2
    exit 1
    ;;
esac

TMP_DIR="$(mktemp -d)"
MOUNT_POINT=""
cleanup() {
  if [[ -n "$MOUNT_POINT" ]]; then
    hdiutil detach "$MOUNT_POINT" -quiet >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

# Authorization for private forks. Kept in a plain string: bash 3.2 (macOS) stops on an empty
# "${array[@]}" under set -u.
TOKEN="${SERIKA_GITHUB_TOKEN:-${GITHUB_TOKEN:-}}"
fetch() {
  if [[ -n "$TOKEN" ]]; then
    curl -fsSL -H "Authorization: Bearer ${TOKEN}" "$@"
  else
    curl -fsSL "$@"
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

install_from_dir() {
  local src_dir="$1"
  mkdir -p "$PREFIX/bin"
  install -m 0755 "$src_dir/serika" "$PREFIX/bin/serika"
  if [[ -f "$src_dir/serika-desktop" ]]; then
    install -m 0755 "$src_dir/serika-desktop" "$PREFIX/bin/serika-desktop"
  fi
  "$PREFIX/bin/serika" setup --prefix "$PREFIX"
}

# The release tag to take the desktop app from (v1.2.3).
release_tag() {
  if [[ "$VERSION" != "latest" ]]; then
    case "$VERSION" in v*) echo "$VERSION" ;; *) echo "v$VERSION" ;; esac
    return 0
  fi
  local tag
  tag="$(fetch "https://api.github.com/repos/${REPO}/releases/latest" 2>/dev/null \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)" || true
  if [[ -z "$tag" ]]; then
    # Without the API (rate limit): the web page redirects to the newest tag.
    tag="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest" 2>/dev/null)" || true
    tag="${tag##*/}"
  fi
  [[ "$tag" == v* ]] && echo "$tag"
}

wants_desktop() {
  case "$DESKTOP" in
    1|yes|true) return 0 ;;
    0|no|false) return 1 ;;
  esac
  # Piped into bash, stdin is this script: ask on the terminal itself, when there is one.
  if [[ -t 1 ]] && { : </dev/tty; } 2>/dev/null; then
    local answer=""
    printf "Install the Serika Code desktop app in Applications too? [Y/n] " >/dev/tty
    read -r answer </dev/tty || answer=""
    case "$answer" in
      n*|N*) return 1 ;;
      *) return 0 ;;
    esac
  fi
  echo "==> Skipping the desktop app (no terminal to ask in). Re-run with --desktop to install it."
  return 1
}

# Serika Code.app from the release's universal .dmg into /Applications (or ~/Applications).
install_mac_app() {
  local tag version dmg url dest_dir
  tag="$(release_tag)" || true
  if [[ -z "$tag" ]]; then
    echo "Could not find the latest release; get the .dmg from https://github.com/${REPO}/releases" >&2
    return 1
  fi
  version="${tag#v}"
  dmg="serika-code-${version}-macos-universal.dmg"
  url="https://github.com/${REPO}/releases/download/${tag}/${dmg}"
  echo "==> Downloading ${dmg}..."
  if ! fetch "$url" -o "${TMP_DIR}/${dmg}"; then
    echo "Release ${tag} has no macOS app (${dmg})." >&2
    return 1
  fi
  local expected
  expected="$(fetch "${url}.sha256" 2>/dev/null | awk '{print $1}' | head -n1)" || true
  if [[ -n "$expected" ]]; then
    if [[ "$(sha256_of "${TMP_DIR}/${dmg}")" != "$expected" ]]; then
      echo "SHA-256 verification failed for ${dmg}!" >&2
      return 1
    fi
    echo "==> SHA-256 checksum verified."
  fi
  MOUNT_POINT="${TMP_DIR}/dmg"
  mkdir -p "$MOUNT_POINT"
  # Called as `install_mac_app || ...`, so set -e is off in here: check every step.
  if ! hdiutil attach "${TMP_DIR}/${dmg}" -nobrowse -readonly -noautoopen -mountpoint "$MOUNT_POINT" -quiet \
    || [[ ! -d "${MOUNT_POINT}/Serika Code.app" ]]; then
    echo "Could not open ${dmg}." >&2
    return 1
  fi
  dest_dir="/Applications"
  if [[ ! -w "$dest_dir" ]]; then
    dest_dir="$HOME/Applications"
    mkdir -p "$dest_dir"
  fi
  if pgrep -xq serika-code 2>/dev/null; then
    echo "==> Serika Code is running; quit it to finish replacing it." >&2
  fi
  # Copy next to the old app first, then swap, so a failed copy leaves the old one in place.
  # ditto keeps the bundle's signature. curl sets no quarantine flag, so macOS opens the app
  # without the "cannot check it for malicious software" prompt.
  rm -rf "${dest_dir}/.Serika Code.app.new"
  if ! ditto "${MOUNT_POINT}/Serika Code.app" "${dest_dir}/.Serika Code.app.new"; then
    rm -rf "${dest_dir}/.Serika Code.app.new"
    echo "Could not copy Serika Code.app to ${dest_dir}." >&2
    return 1
  fi
  rm -rf "${dest_dir}/Serika Code.app"
  mv "${dest_dir}/.Serika Code.app.new" "${dest_dir}/Serika Code.app" || return 1
  hdiutil detach "$MOUNT_POINT" -quiet || true
  MOUNT_POINT=""
  # `serika setup` makes a small launcher for the older desktop in ~/Applications when the real
  # app is missing; with the real app in /Applications it would be a second "Serika Code".
  local launcher="$HOME/Applications/Serika Code.app"
  if [[ "$dest_dir" != "$HOME/Applications" && -f "$launcher/Contents/MacOS/serika-desktop" \
    && ! -f "$launcher/Contents/MacOS/serika-code" ]]; then
    rm -rf "$launcher"
  fi
  echo "==> Installed ${dest_dir}/Serika Code.app (open it from Launchpad, or run: serika desktop)"
}

# After the command line: the desktop app.
finish() {
  if [[ "$OS" == "Darwin" ]]; then
    if wants_desktop; then
      install_mac_app || echo "The command line is installed; the desktop app was not." >&2
    fi
  else
    echo "==> Desktop app: the AppImage or .deb from https://github.com/${REPO}/releases"
  fi
  exit 0
}

if [[ "$FROM_SOURCE" -eq 0 && -f "./target/release/serika" ]]; then
  echo "==> Installing from local ./target/release build..."
  install_from_dir "./target/release"
  finish
fi

if [[ "$FROM_SOURCE" -eq 0 ]]; then
  ASSET="serika-code-${TARGET}.tar.gz"
  if [[ "$VERSION" == "latest" ]]; then
    BASE_URL="https://github.com/${REPO}/releases/latest/download"
  else
    BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
  fi

  echo "==> Downloading ${ASSET} from ${REPO} (${VERSION})..."
  if fetch "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}" 2>/dev/null; then
    if fetch "${BASE_URL}/SHA256SUMS" -o "${TMP_DIR}/SHA256SUMS" 2>/dev/null; then
      EXPECTED="$(grep -F " ${ASSET}" "${TMP_DIR}/SHA256SUMS" | awk '{print $1}' | head -n1)" || true
      if [[ -n "$EXPECTED" ]]; then
        ACTUAL="$(sha256_of "${TMP_DIR}/${ASSET}")"
        if [[ "$ACTUAL" != "$EXPECTED" ]]; then
          echo "SHA-256 verification failed for ${ASSET}!" >&2
          exit 1
        fi
        echo "==> SHA-256 checksum verified."
      fi
    fi
    mkdir -p "${TMP_DIR}/extracted"
    tar -xzf "${TMP_DIR}/${ASSET}" -C "${TMP_DIR}/extracted"
    BIN_FOUND="$(find "${TMP_DIR}/extracted" -name serika -type f | head -n1)"
    if [[ -n "$BIN_FOUND" ]]; then
      install_from_dir "$(dirname "$BIN_FOUND")"
      finish
    fi
  else
    echo "==> No prebuilt release archive found at ${BASE_URL}/${ASSET}; falling back to source build..."
  fi
fi

if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo is required to build from source. Install Rust via https://rustup.rs" >&2
  exit 1
fi

if [[ -f "./Cargo.toml" && -d "./crates/serika-cli" ]]; then
  echo "==> Building Serika Code from current repository..."
  cargo build --release --workspace
  install_from_dir "./target/release"
else
  echo "==> Cloning https://github.com/${REPO}.git..."
  git clone --depth 1 "https://github.com/${REPO}.git" "${TMP_DIR}/src"
  (cd "${TMP_DIR}/src" && cargo build --release --workspace)
  install_from_dir "${TMP_DIR}/src/target/release"
fi
finish
