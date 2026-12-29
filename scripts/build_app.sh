#!/usr/bin/env bash
# Build croft's own window (crates/croft-software-app) and pack it with the
# croft it runs, for the machine this runs on:
#   macOS: target/app/Croft.app, signed ad hoc
#   Linux: target/app/croft-app.tar.gz, to unpack into ~/.local or /usr/local
#
# Usage: scripts/build_app.sh [--croft <path>] [--profile <name>]
#   --croft    a croft already built, instead of building one
#   --profile  the cargo profile to build with (default: release)
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

croft=""
profile=release
while [ $# -gt 0 ]; do
  case "$1" in
    --croft)   croft="${2:?--croft needs a path}"; shift 2 ;;
    --profile) profile="${2:?--profile needs a name}"; shift 2 ;;
    *) sed -n '2,10p' "${BASH_SOURCE[0]}" >&2; exit 2 ;;
  esac
done

target="${CARGO_TARGET_DIR:-target}"
built="$target/$profile"
[ "$profile" = dev ] && built="$target/debug"
if [ -z "$croft" ]; then
  cargo build --locked --profile "$profile" --bin croft
  croft="$built/croft"
fi
cargo build --locked --profile "$profile" -p croft-software-app --example croft-app
window="$built/examples/croft-app"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
assets=crates/croft-software-app/assets
out="$target/app"
rm -rf "$out"
mkdir -p "$out"

if [ "$(uname -s)" = Darwin ]; then
  app="$out/Croft.app/Contents"
  mkdir -p "$app/MacOS" "$app/Resources"
  cp "$croft" "$app/MacOS/croft"
  cp "$window" "$app/MacOS/croft-app"
  cp LICENSE "$assets/SymbolsNerdFont-LICENSE" "$app/Resources/"
  icons="$out/croft.iconset"
  mkdir "$icons"
  for size in 16 32 128 256 512; do
    sips -z $size $size "$assets/icon.png" --out "$icons/icon_${size}x${size}.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) "$assets/icon.png" \
      --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$icons" -o "$app/Resources/croft.icns"
  rm -r "$icons"
  sed "s/@VERSION@/$version/g" crates/croft-software-app/assets/Info.plist > "$app/Info.plist"
  plutil -lint "$app/Info.plist"
  codesign --force --sign - "$app/MacOS/croft"
  codesign --force --sign - "$out/Croft.app"
  codesign --verify --deep --strict "$out/Croft.app"
  echo "$out/Croft.app"
else
  tree="$out/tree"
  id=software.croft.Croft
  install -Dm755 "$croft" "$tree/lib/croft-app/croft"
  install -Dm755 "$window" "$tree/lib/croft-app/croft-app"
  install -Dm644 LICENSE "$tree/share/doc/croft-app/LICENSE"
  install -Dm644 "$assets/SymbolsNerdFont-LICENSE" -t "$tree/share/doc/croft-app"
  install -Dm644 "$assets/$id.desktop" -t "$tree/share/applications"
  install -Dm644 "$assets/icon.png" "$tree/share/icons/hicolor/1024x1024/apps/$id.png"
  mkdir -p "$tree/bin"
  # Only the window goes on the PATH: a croft that is there already stays.
  ln -s ../lib/croft-app/croft-app "$tree/bin/croft-app"
  tar -czf "$out/croft-app.tar.gz" --owner=0 --group=0 -C "$tree" .
  rm -r "$tree"
  echo "$out/croft-app.tar.gz"
fi
