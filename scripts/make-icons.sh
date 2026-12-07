#!/usr/bin/env bash
# Regenerate assets/icon.icns (macOS) and assets/icon.ico (Windows) from assets/icon.svg.
# Needs resvg (`nix run nixpkgs#resvg`, or on PATH) and macOS's iconutil. Commit the outputs.
set -euo pipefail
cd "$(dirname "$0")/.."

resvg=(resvg)
command -v resvg >/dev/null || resvg=(nix run nixpkgs#resvg --)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
render() { "${resvg[@]}" --width "$1" --height "$1" assets/icon.svg "$2"; }

# macOS: an .iconset folder, then iconutil.
set_dir="$work/icon.iconset"
mkdir -p "$set_dir"
for size in 16 32 128 256 512; do
  render "$size" "$set_dir/icon_${size}x${size}.png"
  render "$((size * 2))" "$set_dir/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$set_dir" -o assets/icon.icns

# Windows: an .ico holding PNG images (Vista and later read these at every size).
sizes=(16 20 24 32 40 48 64 128 256)
for size in "${sizes[@]}"; do render "$size" "$work/ico-$size.png"; done
python3 - "$work" assets/icon.ico "${sizes[@]}" <<'PY'
import struct, sys
work, out, sizes = sys.argv[1], sys.argv[2], [int(s) for s in sys.argv[3:]]
images = [open(f"{work}/ico-{s}.png", "rb").read() for s in sizes]
header = struct.pack("<HHH", 0, 1, len(images))
offset = len(header) + 16 * len(images)
entries = b""
for size, data in zip(sizes, images):
    dim = 0 if size >= 256 else size  # 0 means 256 in ICONDIRENTRY
    entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
with open(out, "wb") as f:
    f.write(header + entries + b"".join(images))
PY

ls -l assets/icon.icns assets/icon.ico
