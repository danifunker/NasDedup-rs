#!/usr/bin/env python3
"""Make a small made-up NAS volume with known copies in it, and run the hub on it.

    python scripts/sample-nas.py            as docker/compose.yml does it: --quick --compare
    python scripts/sample-nas.py --full     read everything, and look inside archives
    python scripts/sample-nas.py --make     only make the files

Everything is under sample-nas (not in git; not under `target`, which the rules take for a
build tree and do not read in full) and is made anew each time: `volume1` is the volume,
`data` the index and the report. Two rounds are run, with changes to the files in between,
and what the hub finds is checked against what was put there. Needs Python 3.9, nothing else.
"""
import argparse
import hashlib
import json
import os
import random
import shutil
import sqlite3
import subprocess
import sys
import threading
import time
import zipfile
from contextlib import closing
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
HOME = REPO / "sample-nas"
VOLUME = HOME / "volume1"
DATA = HOME / "data"
KB, MB = 1 << 10, 1 << 20
ROUND_LIMIT = 120


def put(path, seed, size):
    """The same seed and size give the same bytes, so a copy is a second call."""
    path = VOLUME / path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(random.Random(seed).randbytes(size))
    return path


def make():
    # Only what an earlier run made is removed.
    if HOME.exists() and {p.name for p in HOME.iterdir()} - {"volume1", "data"}:
        sys.exit(f"error: {HOME} holds something else; move it away first")
    if HOME.exists():
        shutil.rmtree(HOME)
    DATA.mkdir(parents=True)
    # One film twice, under two names.
    put("Media/Movies/Big Film (1999).mkv", "film", 3 * MB)
    put("homes/dani/Videos/film copy.mkv", "film", 3 * MB)
    # Same size, other contents: not a copy.
    put("Media/Movies/Other Film.mkv", "other film", 3 * MB)
    # A whole folder twice.
    for n in range(6):
        for folder in ("PersonalMedia/2019 Été & Co", "OldBackups/laptop/Pictures/2019"):
            put(f"{folder}/IMG_{n:04}.jpg", f"photo {n}", 400 * KB + n)
    # An archive, with its files unpacked beside it.
    tool = [put(f"Software/tool/{n}.bin", n, 300 * KB) for n in ("app", "data", "help")]
    with zipfile.ZipFile(VOLUME / "Software/tool.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for f in tool:
            z.write(f, f.name)
    # One file with two names takes its space once: nothing to free.
    game = put("ConsoleGames/game.iso", "game", 2 * MB)
    os.link(game, VOLUME / "ConsoleGames/game (link).iso")
    put("ScannedDocuments/empty.txt", "", 0)
    put("ScannedDocuments/letter.pdf", "letter", 80 * KB)
    # Copies in places that are left out.
    for folder in ("Time Machine", "ActiveBackupforBusiness", "@docker/layer", "Media/@eaDir"):
        put(f"{folder}/film.mkv", "film", 3 * MB)


def change():
    """What a day does: a copy goes, another comes, a file moves, one is rewritten."""
    (VOLUME / "homes/dani/Videos/film copy.mkv").unlink()
    put("downloads/other.mkv", "other film", 3 * MB)
    os.rename(VOLUME / "Software/tool", VOLUME / "Software/tool-1.0")
    put("ScannedDocuments/letter.pdf", "new letter", 90 * KB)
    # The hub does one round a day and remembers it. This is the next day.
    with closing(sqlite3.connect(DATA / "nas-agent.db")) as db, db:
        db.execute("DELETE FROM meta WHERE key = 'service_last_round'")


def state():
    out = {}
    for path in sorted(VOLUME.rglob("*")):
        s = path.stat()
        what = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else "folder"
        out[str(path)] = (s.st_size, s.st_mtime_ns, s.st_mode, what)
    return out


def hub(program, *args):
    env = {**os.environ, "NASDEDUP_DB": str(DATA / "nas-agent.db"),
           "NASDEDUP_HUB_DB": str(DATA / "hub.db")}
    return dict(args=[str(program), *args], env=env, stdout=subprocess.PIPE,
                encoding="utf-8", errors="replace")


def one_round(program, full):
    args = ["serve", f"--shares={VOLUME}", f"--exclude={VOLUME / 'Time Machine'}",
            f"--exclude={VOLUME / 'ActiveBackupforBusiness'}", "--compare",
            f"--report={DATA / 'report'}"]
    args += ["--confirm"] if full else ["--quick"]
    before, start, done = state(), time.time(), False
    child = subprocess.Popen(**hub(program, *args), stderr=subprocess.STDOUT)
    limit = threading.Timer(ROUND_LIMIT, child.kill)
    limit.start()
    try:
        for line in child.stdout:
            print("   ", line.rstrip())
            if "the next round starts" in line:
                done = True
                break
    finally:
        limit.cancel()
        child.kill()
        child.wait()
    if not done:
        sys.exit("error: the round did not finish")
    print(f"    ({time.time() - start:.1f} s)")
    if state() != before:
        sys.exit("error: the hub changed the sample files")


def show(program, what):
    out = subprocess.run(**hub(program, "show", what, "--format", "json"), check=True)
    return json.loads(out.stdout)


def copies(program):
    """Groups of copies as sets of paths inside the volume, and whether all are certain."""
    found = show(program, "duplicates")["result"]["items"]
    groups = {frozenset(p["path"].split("/volume1/")[1] for p in i["paths"]) for i in found}
    return groups, all(i["confirmed"] for i in found)


def check(what, found, expected):
    if found != expected:
        sys.exit(f"error: {what}\n  expected {expected}\n  found    {found}")
    print(f"OK: {what}")


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--full", action="store_true", help="read everything, not only names and sizes")
    p.add_argument("--make", action="store_true", help="only make the files")
    a = p.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    make()
    print(f"The volume is {VOLUME}")
    if a.make:
        return
    subprocess.run(["cargo", "build", "-q", "-p", "nasdedup-hub"], cwd=REPO, check=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
    program = target / "debug" / ("nasdedup-hub.exe" if os.name == "nt" else "nasdedup-hub")

    photos = frozenset({"PersonalMedia/2019 Été & Co", "OldBackups/laptop/Pictures/2019"})
    film = frozenset({"Media/Movies/Big Film (1999).mkv", "homes/dani/Videos/film copy.mkv"})
    other = frozenset({"Media/Movies/Other Film.mkv", "downloads/other.mkv"})
    one_round(program, a.full)
    check("the copies, and nothing else", copies(program), ({photos, film}, a.full))
    unpacked = [i["path"].split("/volume1/")[1] for i in show(program, "extracted")["result"]]
    check("the unpacked archive, when archives are opened", unpacked,
          ["Software/tool.zip"] if a.full else [])
    print("Now the files change")
    change()
    one_round(program, a.full)
    check("the copies after the change", copies(program), ({photos, other}, a.full))
    print(f"The report is {DATA / 'report' / 'report.html'}")
    print("To ask the index yourself, give any `show` command this option:")
    print(f"  --db {DATA / 'nas-agent.db'}")


if __name__ == "__main__":
    main()
