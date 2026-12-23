#!/usr/bin/env python3
"""Make NASTest: about 1 GB of real, free files of every kind NasDedup is to understand.

    python scripts/nas-test-set.py [--discs FOLDER] [TARGET]     default target: NASTest here

Copy the result to the NAS and scan it. The files are downloaded from the addresses in
nas-test-set.tsv, which also has their licences, and kept in TARGET.work for the next time.
FOLDER holds the USBODE test discs, which are not on the web; without it they are left out.
README.txt in the result says what is there, what is a copy of what, and whom to credit.

Neither the files nor the discs go into git. Needs Python 3.9 with Pillow, and on the PATH:
ffmpeg, rb-cli (rusty-backup) and chdman. A tool that is elsewhere is named by an environment
variable: FFMPEG, RB_CLI, CHDMAN.
"""
import argparse
import csv
import hashlib
import io
import os
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

from PIL import Image

HERE = Path(__file__).resolve().parent
AGENT = {"User-Agent": "nas-test-set/1.0"}

README = """\
NASTest - put together by scripts/nas-test-set.py of NasDedup-rs, from free files.
Each folder here stands for one share of a NAS. Leave "Excluded" out of a scan.

EXACT COPIES (the same bytes)
  HomePhotos/2022 Québec and Goa     = Backups/old-pc/Pictures/2022 Québec and Goa
  HomePhotos/Cats/Black tabby.jpg = Users/alex/Phone/DCIM/Black tabby (1).jpg
  Users/alex/Documents               = Backups/old-pc/Documents
  Media/Movies/Sintel (2010)/...1080p = Users/alex/Videos/sintel final.mp4, and in Excluded
  Media/Music/.../Maple Leaf Rag.flac = Users/alex/Desktop/Maple Leaf Rag.flac
  Downloads/Programs/putty.exe       = PUTTY.EXE inside putty.zip beside it
  Downloads/Disk images/FreeDOS/144m/x86BOOT.img = Backups/old-pc/freedos boot.img
  Downloads/Discs/usbode-audio-sampler.bin = Backups/old-pc/usbode & audio-sampler copy.bin

THE SAME CONTENT IN OTHER FORMS (to be recognised later)
  usbode-audio-sampler.bin/.cue, a data and an audio track:
                       usbode-audio-test.chd is the same disc; Audio-only.bin is its audio track
  TinyCore-current.iso also as CHD
  Small Mac Disk       an Apple-partitioned HFS disk: raw (.hda), CHD, and the raw one in a ZIP
  Trailers             Sintel in 1080p and 720p, Big Buck Bunny in 1080p and 480p
  Maple Leaf Rag       FLAC, MP3, M4A and Ogg; the other songs as FLAC and MP3
  Alice in Wonderland  text, HTML and EPUB
  Photos               Users/alex/Phone/Sent has them smaller; one is also there as a PNG, one rotated

ARCHIVES
  Games/Freedoom/freedoom-0.13.0.zip     unpacked beside it
  Downloads/Disk images/FreeDOS.zip      unpacked beside it
  Backups/documents.tar.gz               Documents, which also lie unpacked
  Backups/everything.zip                 holds photos.zip (an archive in an archive) and Documents

SIBLINGS (mostly the same files)
  Downloads/Programs/jq-1.7.1.zip   was unpacked to Users/alex/Projects/jq, where README.md was
                                    changed, ChangeLog deleted and a build folder added
  Small Mac Disk later.chd          is Small Mac Disk with one file changed, one gone and one new
  Downloads/Disk images/FreeDOS     the start disks of 120m, 144m and 720k

NOT COPIES
  HomePhotos/2022 Kittens                two shots of one scene, seconds apart
  Media/Movies                           three different films

A WRONG CUE SHEET
  Downloads/Discs/mixedmode-both.cue     says 2352 bytes a sector; the .bin is a plain ISO of 2048,
                                         with sound after it

TO RUN
  TinyCore-current.iso and FreeDOS/144m/x86BOOT.img start a PC or an emulator; the .wad files are for
  any Doom engine; the programs in Downloads/Programs are for Windows (.exe) and Linux.

CREDITS. Changed here: tags were added to the music, and some photos were made smaller.
"""

# file, target name, tags
MUSIC = [
    ("maple", "Zachary Brewster-Geisz/The Cell-Phone (2006)", "Maple Leaf Rag",
     {"artist": "Zachary Brewster-Geisz", "composer": "Scott Joplin", "date": "2006",
      "album": "The Cell-Phone: Music from the Motion Picture Soundtrack", "genre": "Ragtime"}),
    ("stars", "Sousa's Band/The Stars and Stripes Forever (1906)", "The Stars and Stripes Forever",
     {"artist": "Sousa's Band", "composer": "John Philip Sousa", "date": "1906",
      "album": "The Stars and Stripes Forever", "genre": "March"}),
    ("charleston", "Golden Gate Orchestra/Charleston (1925)", "Charleston",
     {"artist": "Golden Gate Orchestra", "composer": "James P. Johnson", "date": "1925",
      "album": "Charleston", "genre": "Jazz"}),
]

PHOTOS = {
    "2022 Québec and Goa": {"squirrel": "Black squirrel", "candolim": "Candolim beach"},
    "2022 Kittens": {"kitten-06": "Kitten 06", "kitten-07": "Kitten 07"},
    "Cats": {"tabby": "Black tabby", "scratching": "Cat scratching"},
    "Travel": {"vizag": "2008 Vizag beach", "lime-street": "2020 Lime Street",
               "luxembourg": "2024 Luxembourg", "station": "2026 City Hall station"},
}

DOCUMENTS = {
    "alice.txt": "Books/Alice in Wonderland.txt", "alice.html": "Books/Alice in Wonderland.html",
    "alice.epub": "Books/Alice in Wonderland.epub", "holmes.epub": "Books/Sherlock Holmes.epub",
    "demo.docx": "Word demonstration.docx", "population.xlsx": "Population by state.xlsx",
}

# The last is made here: the first disc's copy, under the name it has in the USBODE folder.
DISCS = ["usbode-audio-test.chd", "usbode-audio-sampler.bin", "usbode-audio-sampler.cue",
         "Audio-only.bin", "Audio-only.cue", "mixedmode-both.bin", "mixedmode-both.cue",
         "USBODE-MacOS9Driver.iso", "image.iso"]


def tool(name, variable):
    found = os.environ.get(variable) or shutil.which(name)
    if not found:
        sys.exit(f"error: {name} is not on the PATH; put it there or set {variable}")
    return found


def run(*args):
    done = subprocess.run([str(a) for a in args], capture_output=True, text=True, errors="replace")
    if done.returncode:
        sys.exit(f"error: {' '.join(map(str, args))}\n{done.stderr[-2000:]}")


def copy(source, target):
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, target)


def unpack(archive, target):
    with zipfile.ZipFile(archive) as z:
        z.extractall(target)


def fetch(cache, sources):
    """One at a time and without haste, as the sites ask."""
    cache.mkdir(parents=True, exist_ok=True)
    for s in sources:
        path = cache / s["file"]
        tries = 0
        while not path.exists():
            print(f"fetching {s['file']}", flush=True)
            try:
                with urllib.request.urlopen(urllib.request.Request(s["url"], headers=AGENT),
                                            timeout=60) as r:
                    body = r.read()
                path.write_bytes(body)
            except urllib.error.HTTPError as e:
                tries += 1
                if e.code != 429 or tries == 5:
                    sys.exit(f"error: {s['url']}: {e}")
                time.sleep(max(90, int(e.headers.get("Retry-After") or 0)))
            if "wikimedia" in s["url"]:
                time.sleep(25)
        # "-" is a file its site makes anew now and then.
        if s["sha256"] not in ("-", hashlib.sha256(path.read_bytes()).hexdigest()):
            sys.exit(f"error: {path} is not the file it was; look at it, then delete it to "
                     "fetch it again")


def photos(root, cache):
    home, sent = root / "HomePhotos", root / "Users/alex/Phone/Sent"
    sent.mkdir(parents=True)
    for album, shots in PHOTOS.items():
        for file, name in shots.items():
            copy(cache / f"{file}.jpg", home / album / f"{name}.jpg")
            with Image.open(cache / f"{file}.jpg") as p:
                exif = p.getexif()
                small = p.convert("RGB")
                small.thumbnail((1600, 1600))
                small.save(sent / f"{name}.jpg", quality=75, exif=exif)
                if file == "tabby":
                    small.save(sent / f"{name}.png")
                if file == "vizag":
                    small.rotate(90, expand=True).save(sent / f"{name} rotated.jpg", quality=85)
    copy(cache / "tabby.jpg", root / "Users/alex/Phone/DCIM/Black tabby (1).jpg")


def music(root, cache, ffmpeg):
    for file, album, title, tags in MUSIC:
        folder = root / "Media/Music" / album
        folder.mkdir(parents=True)
        given = [a for k, v in {**tags, "title": title, "track": "1"}.items()
                 for a in ("-metadata", f"{k}={v}")]
        for source in sorted(cache.glob(f"{file}.*")):
            # Ogg keeps its tags on the stream; the sound itself is copied as it is.
            streams = [a.replace("-metadata", "-metadata:s:a") for a in given]
            run(ffmpeg, "-y", "-i", source, "-map", "0:a", "-c", "copy", "-map_metadata", "-1",
                *(streams if source.suffix == ".ogg" else given), "-id3v2_version", "3",
                folder / f"{title}{source.suffix}")
    first = root / "Media/Music" / MUSIC[0][1] / "Maple Leaf Rag.flac"
    copy(first, root / "Users/alex/Desktop/Maple Leaf Rag.flac")


def videos(root, cache):
    films, own = root / "Media/Movies", root / "Users/alex/Videos"
    sintel = cache / "sintel-1080p.mp4"
    copy(sintel, films / "Sintel (2010)/Sintel-trailer-1080p.mp4")
    copy(sintel, own / "sintel final.mp4")
    copy(sintel, root / "Excluded/Sintel-trailer-1080p.mp4")
    copy(cache / "sintel-720p.mp4", own / "sintel 720.mp4")
    copy(cache / "bbb-1080p.mov", films / "Big Buck Bunny (2008)/Big Buck Bunny-trailer-1080p.mov")
    copy(cache / "bbb-480p.mov", own / "bunny small.mov")
    unpack(cache / "tos-teaser.zip", films / "Tears of Steel (2012)")


def documents(root, cache):
    for file, name in DOCUMENTS.items():
        copy(cache / file, root / "Users/alex/Documents" / name)
    copy(cache / "rfc9110.pdf", root / "PDFImports/RFC 9110 HTTP Semantics.pdf")
    copy(cache / "cookbook.pdf", root / "PDFImports/Scans/The continental fish cook (1874).pdf")


def programs(root, cache, chdman):
    down = root / "Downloads"
    for file, name in {"putty.exe": "putty.exe", "putty.zip": "putty.zip",
                       "sqlite-tools.zip": "sqlite-tools-win-x64.zip", "jq.tar.gz": "jq-1.7.1.tar.gz",
                       "jq-linux-amd64": "jq-linux-amd64", "hello.deb": "hello_2.10-3_amd64.deb",
                       "rectangle.dmg": "Rectangle0.85.dmg"}.items():
        copy(cache / file, down / "Programs" / name)
    copy(cache / "freedoom.zip", root / "Games/Freedoom/freedoom-0.13.0.zip")
    unpack(cache / "freedoom.zip", root / "Games/Freedoom")
    images = down / "Disk images"
    copy(cache / "freedos-floppies.zip", images / "FreeDOS.zip")
    unpack(cache / "freedos-floppies.zip", images / "FreeDOS")
    copy(images / "FreeDOS/144m/x86BOOT.img", root / "Backups/old-pc/freedos boot.img")
    copy(cache / "tinycore.iso", down / "Discs/TinyCore-current.iso")
    run(chdman, "createcd", "-i", cache / "tinycore.iso", "-o", down / "Discs/TinyCore-current.chd")


def discs(root, folder):
    for name in DISCS:
        copy(folder / name, root / "Downloads/Discs" / name)
    name = "usbode & audio-sampler copy"
    copy(folder / "usbode-audio-sampler.bin", root / f"Backups/old-pc/{name}.bin")
    sheet = (folder / "usbode-audio-sampler.cue").read_bytes()
    (root / f"Backups/old-pc/{name}.cue").write_bytes(
        sheet.replace(b"usbode-audio-sampler", name.encode()))


def mac_disk(root, cache, work, folder, rb, chdman):
    """A hard disk of a classic Mac with what one can use there."""
    files = work / "mac"
    shutil.rmtree(files, ignore_errors=True)
    copy(cache / "alice.txt", files / "Books/Alice in Wonderland")
    copy(cache / "vizag.jpg", files / "Pictures/Vizag beach.jpg")
    copy(cache / "stars.mp3", files / "Music/Stars and Stripes.mp3")
    disk = root / "Downloads/Disk images/Small Mac Disk.hda"
    run(rb, "build", disk, "--size", "32M", "--table", "apm", "--partition",
        "rest:Apple_HFS:MacOS", "--format", "1=hfs:Small Disk", "--folder", f"1={files}")
    if folder:
        # A real extension, with its resource fork.
        source = f"{folder / 'USBODE-MacOS9Driver.iso'}@1"
        for name in ("/Apple*NoIDESCSI", "/Apple CD_DVD Driver-USBODE.sit", "/Readme.txt"):
            run(rb, "cp", source, name, f"{disk}@1", "/")
    run(chdman, "createhd", "-i", disk, "-o", disk.with_suffix(".chd"))
    with zipfile.ZipFile(disk.with_suffix(".zip"), "w", zipfile.ZIP_DEFLATED) as z:
        z.write(disk, disk.name)


def project(root, cache):
    """Source code that was unpacked, worked on and built."""
    source = root / "Downloads/Programs/jq-1.7.1.zip"
    copy(cache / "jq.zip", source)
    place = root / "Users/alex/Projects/jq"
    with zipfile.ZipFile(source) as z:
        for info in z.infolist():
            # As most programs do it: the files keep the date they have in the archive.
            file = place / info.filename.split("/", 1)[1]
            if info.is_dir():
                file.mkdir(parents=True, exist_ok=True)
                continue
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(z.read(info))
            when = time.mktime((*info.date_time, 0, 0, -1))
            os.utime(file, (when, when))
    with open(place / "README.md", "a", encoding="utf-8", newline="\n") as f:
        f.write("\nBuilt here with the default options.\n")
    (place / "ChangeLog").unlink(missing_ok=True)
    copy(cache / "jq-linux-amd64", place / "build/jq")
    (place / "build/config.log").write_text("configure: creating ./config.status\n")


def later_disk(root, cache, rb, chdman):
    """The Mac disk some time later: one file changed, one gone, one new. Only as a CHD."""
    disks = root / "Downloads/Disk images"
    disk = disks / "Small Mac Disk later.hda"
    shutil.copyfile(disks / "Small Mac Disk.hda", disk)
    for args in (("rm", f"{disk}@1", "/Books/Alice in Wonderland"),
                 ("put", f"{disk}@1", cache / "alice.html", "/Books/Alice in Wonderland"),
                 ("rm", f"{disk}@1", "/Music/Stars and Stripes.mp3"),
                 ("put", f"{disk}@1", cache / "maple.mp3", "/Music/Maple Leaf Rag.mp3")):
        run(rb, *args)
    run(chdman, "createhd", "-i", disk, "-o", disk.with_suffix(".chd"))
    disk.unlink()


def backups(root):
    old, own = root / "Backups", root / "Users/alex"
    shutil.copytree(own / "Documents", old / "old-pc/Documents")
    album = "2022 Québec and Goa"
    shutil.copytree(root / "HomePhotos" / album, old / "old-pc/Pictures" / album)
    with tarfile.open(old / "documents.tar.gz", "w:gz") as t:
        t.add(own / "Documents", "Documents")
    inner = io.BytesIO()
    with zipfile.ZipFile(inner, "w") as z:
        for f in sorted((root / "HomePhotos/2022 Kittens").iterdir()):
            z.write(f, f.name)
    with zipfile.ZipFile(old / "everything.zip", "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("photos.zip", inner.getvalue())
        for f in sorted((own / "Documents").rglob("*")):
            z.write(f, f.relative_to(own).as_posix())


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("target", nargs="?", type=Path, default=HERE.parent / "NASTest")
    p.add_argument("--discs", type=Path, help="the folder with the USBODE test discs")
    a = p.parse_args()
    root, work = a.target.absolute(), a.target.absolute().with_name(a.target.name + ".work")
    if root.exists() and any(root.iterdir()):
        sys.exit(f"error: {root} is not empty; delete it first, or name another folder")
    ffmpeg, rb, chdman = (tool("ffmpeg", "FFMPEG"), tool("rb-cli", "RB_CLI"),
                          tool("chdman", "CHDMAN"))
    with open(HERE / "nas-test-set.tsv", encoding="utf-8", newline="") as f:
        sources = list(csv.DictReader(f, delimiter="\t"))
    cache = work / "cache"
    fetch(cache, sources)
    root.mkdir(parents=True, exist_ok=True)
    photos(root, cache)
    music(root, cache, ffmpeg)
    videos(root, cache)
    documents(root, cache)
    programs(root, cache, chdman)
    if a.discs:
        discs(root, a.discs)
    else:
        print("Without --discs: the USBODE discs that README.txt names are left out")
    mac_disk(root, cache, work, a.discs, rb, chdman)
    project(root, cache)
    later_disk(root, cache, rb, chdman)
    backups(root)
    credits = [f"  {s['file']}: {s['credit']}. {s['licence']}\n    {s['url']}\n" for s in sources]
    credits.append("  the USBODE discs: the USBODE project's own test discs\n")
    (root / "README.txt").write_bytes((README + "".join(credits)).encode("utf-8"))
    files = [f for f in root.rglob("*") if f.is_file()]
    print(f"{len(files)} files, {sum(f.stat().st_size for f in files) / 1e6:.0f} MB in {root}")


if __name__ == "__main__":
    main()
