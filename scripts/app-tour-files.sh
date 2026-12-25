#!/bin/bash
# app-tour-files.sh COMMAND FOLDER - a made-up computer for the apps to show: files that are there
# more than once, an archive, pictures, and an index of them at FOLDER/data/agent.db.
set -euo pipefail
command=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
mkdir -p "$2"
at=$(cd "$2" && pwd)
mkdir -p "$at/files/Pictures" "$at/files/Pictures/Old phone" "$at/files/Documents" "$at/files/Downloads" "$at/data"
cd "$at/files"
python3 - <<'PY'
import os, struct, zlib
def png(path, w, h, seed):
    rows = b"".join(b"\0" + bytes(v for x in range(w) for v in ((x * seed) % 256, (y * 2) % 256, (x + y * seed) % 256)) for y in range(h))
    part = lambda k, d: struct.pack(">I", len(d)) + k + d + struct.pack(">I", zlib.crc32(k + d))
    open(path, "wb").write(b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(rows)) + part(b"IEND", b""))
for i in range(1, 9):
    png(f"Pictures/Holiday {i}.png", 320, 240, i + 2)
png("Pictures/Holiday 1 small.png", 160, 120, 3)
for i in range(1, 40):
    open(f"Documents/Letter {i}.txt", "w").write(f"Letter number {i}. " * 40 * i)
open("Downloads/film.bin", "wb").write(os.urandom(3 << 20))
PY
for i in 1 2 3 4; do cp "Pictures/Holiday $i.png" "Pictures/Old phone/IMG_000$i.png"; done
cp Downloads/film.bin "Documents/film copy.bin"
cp Documents/Letter\ 1*.txt Downloads/
(cd Documents && python3 -m zipfile -c ../Downloads/letters.zip Letter\ 2*.txt)
export NASDEDUP_DB="$at/data/agent.db"
"$command" scan --path "$at/files"
"$command" compare
python3 - "$at" <<'PY'
import json, sys, time
at = sys.argv[1]
folders = [f"{at}/files/{f}" for f in ("Pictures", "Documents", "Downloads")]
json.dump({"done": True, "on_open": False, "thorough": True, "folders": folders, "last_check": int(time.time())}, open(f"{at}/data/app.json", "w"))
PY
