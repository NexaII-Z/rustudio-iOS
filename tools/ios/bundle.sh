#!/usr/bin/env bash
# Packs target/<triple>/<profile>/rustudio into an unsigned-for-distribution
# (ad-hoc signed) rustudio.ipa. Usage: tools/ios/bundle.sh <binary> <out.ipa>
set -euo pipefail
BIN="$1"; OUT="$2"
root="$(cd "$(dirname "$0")/../.." && pwd)"
work="$(mktemp -d)"
APP="$work/Payload/rustudio.app"
mkdir -p "$APP"

cp "$BIN" "$APP/rustudio"
strip -x "$APP/rustudio" || true
chmod +x "$APP/rustudio"

# Resources sit next to the executable: paths::resource() looks there first.
cp "$root/api-dump.json" "$APP/"
[ -f "$root/mechanics.json" ] && cp "$root/mechanics.json" "$APP/" || true

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
build="${GITHUB_RUN_NUMBER:-1}"
sed -e "s/__VERSION__/${version:-0.0.0}/" -e "s/__BUILD__/${build}/" "$root/tools/ios/Info.plist" > "$APP/Info.plist"
plutil -lint "$APP/Info.plist"

# Icons: flatten alpha (iOS draws transparent icon pixels black anyway).
src="$root/assets/icons/rustudio-1024.png"
mk() { # <size> <name>
  sips -z "$1" "$1" "$src" --out "$work/i.png" >/dev/null
  sips -s format jpeg "$work/i.png" --out "$work/i.jpg" >/dev/null
  sips -s format png "$work/i.jpg" --out "$APP/$2" >/dev/null
}
mk 120 "AppIcon60x60@2x.png"
mk 180 "AppIcon60x60@3x.png"
mk 152 "AppIcon76x76@2x.png"
mk 167 "AppIcon83.5x83.5@2x.png"

codesign --force --sign - "$APP"
rm -f "$OUT"
( cd "$work" && zip -qry "$OLDPWD/$OUT" Payload )
echo "wrote $OUT ($(du -h "$OUT" | cut -f1))"
