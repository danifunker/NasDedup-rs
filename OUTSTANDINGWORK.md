# Outstanding work

Written 2026-12-22, at the end of milestone 1. Companion to [docs/PLAN.md](docs/PLAN.md), which holds the milestones and their acceptance checks; this file holds what is known to be open, unverified or risky right now. Remove an item in the commit that closes it.

---

## What landed in milestone 1 (context, not work)

- The workspace: `nasdedup-core`, `nasdedup-handlers`, `nasdedup-agent` (`nasdedup`), `nasdedup-hub` (`nasdedup-hub`, skeleton).
- `nasdedup-imageopen`: the private stand-in for rusty-backup's image-opening routing, first slice (see 3a).
- `nasdedup scan` at levels 0-2 into SQLite with delta scans, `--verify`, subtree rescans, and `show scans | errors | rules | version`.
- 48 tests, green on `x86_64-pc-windows-msvc` and `i686-pc-windows-msvc`.
- Full builds (default, `rb-disk`, `rar`) for all three Windows MSVC targets.
- A real scan of a 141,000-file, 153 GiB tree: 298 s first scan (24.7 GiB hashed, the rest at level 1), 28 s rescan that read 9 files.

---

## 1. Not verified yet

### 1a. CI

Runs since 2026-12-22. The whole code was reviewed that day: [clanker/REVIEW.md](clanker/REVIEW.md) has the findings, what was fixed and what is still open.

- The x86_64 macOS tests run under Rosetta and are `continue-on-error`.
- macOS machines can be scarce: a job that finds none in 15 minutes is cancelled and has to be started again.

### 1b. macOS has only run in CI

The tests run on GitHub's ARM machines, volume IDs and the paths of the Data volume (`/Users`) included. Not run: `SF_DATALESS`, the iCloud folders, and anything on one of the user's own Macs.

The Mac app was gone through there too (`scripts/mac-app-tour.sh`). GitHub's Macs run with System Integrity Protection off, so they do not show what a normal Mac refuses to load; `installer/macos-dmg.sh` checks the linked libraries instead. Not tried: Full Disk Access, checking in the background with the app, pairing with a hub, and songs or films beside each other.

### 1b3. Faster scans, and a busy hub

A scan looks at 16 folders at once, and on Windows and a Mac asks a folder for all its files (2026-12-26). Measured on made-up trees on SSDs only: whether several folders at once help on the disks of a NAS, or a Mac that has nothing in memory yet, is not known. On a Mac the scan's threads now have the class `utility` instead of Darwin's background state, which on a Mac with every CPU busy took 280 seconds or more for what this does in 17 (macOS 27, 50,000 empty files, a machine of GitHub's); what it does to a laptop's fan and battery is not known. A hub that is still bringing its indexes together says so after 45 seconds and is asked again; tried with a made-up delay, not with millions of files. The step that looks for siblings took hours on a real NAS and now 15 seconds for a made-up index of 2.3 million files on an SSD; how long it takes on the NAS is not known. Quick refresh files is on the lists of what is there more than once; the lists of songs, videos, pictures, siblings and duplicates still show a deleted file until the next check. Not tried on a NAS, nor from the Mac and Linux apps' menus.

### 1b2. The Linux app

Not tried: a real hub, checking in the background, Wayland, a high resolution, opening files with other programs, and the `.rpm` on Fedora or openSUSE. Distributions older than GTK 4.14 have only the command; an AppImage would bring GTK along.

### 1c. Cloud placeholders

Detection is implemented from the documented attributes (Windows `OFFLINE` / `RECALL_ON_OPEN` / `RECALL_ON_DATA_ACCESS`; macOS `SF_DATALESS`) and has never met a real OneDrive or iCloud folder. Until it has, do not point a scan at one. Milestone 2.

Two things to look at first when a real one is available:

- `platform/windows.rs` calls every reparse point a link. OneDrive marks its files and folders with reparse points of its own, which Windows usually hides from programs. If it does not hide them from us, a synced folder would be recorded as a link and never walked: safe, but wrong.
- Sync providers are read from Explorer's sync root registration, `~/Library` and Dropbox's `info.json`. The development PC cannot test this: its one OneDrive registration belongs to another account and names no folder, and `~/OneDrive` there is not being synced.

### 1e. The Windows app

Run on one PC: Windows 11, 100% scaling, light and dark. Not tried: other scalings or moving between monitors, Windows 10, high contrast, Narrator, the 32-bit and ARM64 builds (they compile), and an index of real size. The progress line only moves between folders, so one very large file looks like a pause. Task dialogs stay light in dark mode; Windows has no dark form.

### 1d. Btrfs, the NAS and moving drives

- The Btrfs UUID ioctl is written from the kernel's header and has never met a Btrfs mount. On the NAS, check that `show volumes` lists one `uuid:` volume for all three shares and that `scan` stores `.../Media/...` paths. The same logic is tested with bind mounts on ext4.
- Windows and Linux should give one NTFS or FAT drive the same ID. The Windows half matches `vol` on four real drives and the spellings are unit-tested, but no drive has been moved between the two.

---

## 2. Known gaps in the scanner

| Gap | Effect today | Milestone |
| --- | --- | --- |
| NTFS and FAT drives on macOS | macOS reports a UUID it derives itself, so such a drive has another ID on a Mac than on Windows or Linux | 2 |
| Created dates | On Linux they need `statx` (kernel 4.11), so a Synology with kernel 4.4 gives none and siblings cannot say when an archive was unpacked there. Not checked on the NAS | 7 |
| Moved drives | A drive scanned on two machines stays with the first; the other is told so and leaves it out, until the first computer is removed on the hub | 5 |
| Likely copies on two computers | Only a full read makes them certain, and the hub cannot ask an agent for one yet. A scan without `--quick` reads everything anyway | 6 |
| Pairing with a hub without web pages | Not possible: a computer is let in on them, so `--agents` needs `--web` | 5 |
| Synced folders | The app leaves them out and says so: OneDrive, iCloud, Dropbox, Google Drive, Synology Drive, Syncthing, Resilio Sync, Nextcloud, ownCloud and MEGA, known by what the system or the program says or by the mark it leaves in the folder (`platform/sync.rs`). The marks are from documentation, not from a real folder of each. On a Mac, Desktop and Documents kept in iCloud are not recognised. There is no way yet to have a synced folder checked | 8 |
| Everything on this computer | On Linux every disk in the computer that the kernel does not call removable, but no ZFS dataset besides `/`; on a Mac the startup disk, so a second internal disk has to be added by hand; on Windows drive C: | 8 |
| A hub at another port | The app only says that it cannot be reached. It could try the test container's port too, or say what to add | 5 |
| Damaged files | The hub reads its files again every month (`recheck.rs`); a computer does it only with `nasdedup recheck` or `service --recheck`. Files never read in full cannot be checked. A damaged file is told by its unchanged ctime, so one restored or copied over is not. Not tried on a disk that really fails, nor on Btrfs with a wrong checksum | 6 |
| Changing the hub's password | Only with `nasdedup-hub reset-password`; it belongs on the Settings page | 7 |
| A report to save from the app | The hub writes `report.html` and `duplicates.csv`; the app has only its Advanced pages. The form is not decided | 7 |
| The hub's written report | `/data/report` covers the hub's own files only; the web pages cover all computers | 6 |
| RAR | Unpacked in Rust (`rars`), solid ones too. Not read: files split over several volumes (listed only), and encrypted ones | 3 |
| Space extras | Shadow copies need an administrator; macOS purgeable space and Btrfs snapshot sizes are listed as not known | 2 |
| Files the system holds open | `pagefile.sys` and the like cannot be opened, so they are a problem in the scan's list and an item in its space report | 2 |
| Building fills a small disk | `target` takes several GB for all targets. C: on the development PC filled up once; `cargo clean` frees it | - |
| Sector-level clones | A clone has its original's ID on every platform and is taken for the same volume; scanning it ends the original's rows. Give it its own `--volume-id`. The volume GUID path is no answer: Windows makes it up per machine for many external drives | 2 |
| Btrfs on Windows (WinBtrfs) | Identified by a 32-bit serial (`win:`), so not recognised on Linux | 2 |
| Network share names | `nas`, `nas.local` and an IP address are three different shares. A share scanned over the network is also a different volume from the same folder scanned by the NAS's own agent, so its files must not count as a second copy | 6 |
| Scanning `/` on macOS | Stops at the Data volume, which is another device; scan `/System/Volumes/Data` or `/Users` | 2 |
| Databases from before milestone 2 | Windows volume IDs changed from `win:` to `ntfs:` or `fat:`, so the next scan sees a new volume. Start a new database | - |
| Cost of low priority | On the development PC's SSD it halves single-thread hashing (893 against 1,804 MB/s, eight files of 64-577 MB). `scan --full-speed` turns it off. Measure both on the NAS | 2 |
| Members that cannot be read | Encrypted ones; Shrink, Reduce and Implode in a ZIP. They are listed with size and CRC32, and an archive among them stays closed, with a note | 3 |
| RAR in several volumes | Each volume is listed on its own; a file that crosses two has no usable checksum in the first | 3 |
| Cabinets of a set | A file that crosses into another cabinet makes the reader refuse the whole one: it lists nothing, with a note | 3 |
| Members with one name | In a ZIP only the last is listed and in a cabinet only the first is hashed; the archive never counts as unpacked | 3 |
| Large cabinets | The reader starts over for each file, so past 2 GiB of that work the rest are listed without a hash | 3 |
| LHA names | UTF-8 names, and Latin-1 ones in an archive marked as made on an Amiga, are read. Any other letter outside ASCII is spelled `%xx`, since the archive does not say its code page; that includes Amiga files packed on Unix | 3 |
| Outside programs | Run with the agent's own rights, on a copy, outside the helper that confines our own handlers. On Windows, what such a program started itself is not ended with it. The copy costs a full write to scratch | 3 |
| Member times | ZIP, RAR 4, LHA and CAB often store local time only, which is ignored, since its zone is unknown | 3 |
| 7z memory | A 7z with a very large dictionary is decompressed with that much memory when it holds an inner archive; the reader version we can use has no working limit | 3 |
| Rust floor | 1.89 since the RAR reader; `sevenz-rust2` beyond 0.20 needs 1.93 | - |
| Archives in the Windows app | Opened by its scans, but no page lists them; use `show contents` | 7 |
| Disk images | Not read: VMDK in several files, sparse images with more than about 1 GB in them, QCOW2 with snapshots or Zstandard, NDIF and other DMGs from before Mac OS X 10.2, partition tables with 4096-byte sectors. Bare Btrfs, ReiserFS and UFS2 images are not recognised (inside a partition they are). Images of the C64 and other 8-bit machines have no reader | 4 |
| Disc images | CDI and NRG are not read; a GDI is known by its tracks, not by its `.gdi` file | 4 |
| One game as CHD and as GDI | Recognised when every track is the same. A folder with one other track, or another dump of the game, is not compared as a whole | 6 |
| Old Mac archives | Not read: StuffIt X, and a self-extracting Compact Pro whose name does not end in `.sea` | 4 |
| Songs | Opus, WMA, APE, WavPack and Musepack cannot be decoded, so only title, artist and length speak for them. Music inside archives is not looked at. Of songs over 20 minutes only that much is compared. An answer counts from the next check on, and cannot be taken back on a page. Tried on 175 real files, 30 songs in all their versions; not yet on a whole collection of 26,000, nor its time on the NAS | 6 |
| Pictures | Read are JPEG, HEIC, PNG and WebP; camera raw files, TIFF, AVIF, GIF and BMP are not, so a raw file and its JPEG are not brought together. No HEIC from a real iPhone was tried, nor its preview. A copy that has lost its date cannot be told from a nearly identical neighbour in a series, and may be listed with that one. A crop is only found by the camera's date | 7 |
| Videos | Read are MP4, MOV, MKV, WebM, MPEG, VOB, TS and M2TS; AVI, WMV and fragmented MP4 are not. A copy made faster for PAL (4 %), or another cut with scenes moved, is not found, nor anything under a minute and a half. The language is what the file says, which may be wrong. Tried on 76 real files and two whole seasons | 6 |
| Films on discs | DVD and Blu-ray images, and a DVD in a folder, are compared by their titles. No DVD that was made in a factory was tried, only one laid out by hand and two AVCHD discs. A disc that is still encrypted is not compared. Not done: a Blu-ray folder whose film is cut into several clips, a DVD folder with several episodes in one title set, discs inside CHD or ZIP files, and the size of interlaced HEVC | 6 |
| Documents | Scanned pages have no text (no OCR), and nothing before Word 97 is read. Texts under 24 words say too little. Documents inside archives are not looked at | 6 |
| Potential cleanup | Recycle bins and what an old Windows left cannot be put on a list: the system empties those. Goes by names and places, so a scan with `--quick` is enough | 7 |
| Cleanup scripts | Tried for real in PowerShell, Git Bash, WSL and Linux, on made-up files and copies of the test set. Not tried: on a Mac, on a Synology over SSH, and a share's `#recycle` when files are deleted over SMB. A path longer than Windows allows is left and logged. Whether a share has a recycle bin is seen by its `#recycle` folder, which some users may not see; then the script leaves the files | 7 |
| All computers in the app | An answer about two songs, videos or pictures is only given on the hub's pages there. The hub still does all comparing; computers only read what it found. The copy takes as much disk as the hub's index, and the hub keeps one more of it | 7 |
| Previews | A browser shows no HEIC but Safari, and plays no AVI and not every MKV; there is a playlist for VLC instead. Of a picture on another computer only a very small copy is shown | 7 |
| Search | Reads every name each time: not measured with a million files on the NAS | 7 |
| In the background | Only while the user is signed in. The Mac's launch agent and the Linux unit are only tried by CI | 8 |
| Opened overnight | The nightly rounds open what they read in full; `nasdedup compare --confirm` and "Compare fully" in the app only hash, and the next full scan opens it. A file being read when the time is up is finished, which can take hours for a large archive. Not measured on the NAS | 7 |
| Hashing parallelism | Parallel within one directory only; a folder of single large files hashes one at a time | 2 (measure on the NAS first: parallel reads on spinning disks may not help) |
| Level 1 sniffing | Reads the first 64 KiB of each new or changed file, as the brief asks; on a build tree that is most of the scan time | 2 (measure, then consider a rule to turn it off) |
| Windows last-access time | Reads do not update it on a default install, but the scanner does not suppress it where an admin has turned it on | 2 |

---

## 3. Risks

### 3a. rusty-backup as a library - decided: a private stand-in crate

Full detail in [docs/rusty-backup-dependency.md](docs/rusty-backup-dependency.md).

- The format crates (`disk-core`, `part-tables`, `dsk-*`, `fs-*`, `arc-mac`) are clean: no GUI, no C, and they build on all three Windows targets.
- The dispatch ("open any image, list partitions, open a filesystem") is in rusty-backup's application, not in a crate. Rather than wait for that to change, it is being ported into `crates/nasdedup-imageopen` (`publish = false`), behind an API with no rusty-backup types in it, to be replaced by rusty-backup's own crate later.
- Works and is tested: raw images, VHD, VHDX, VMDK, VDI, QCOW2, DMG, sparse images, 2IMG and DiskCopy 4.2; MBR, GPT, Apple's map and bare volumes; FAT, exFAT, NTFS, HFS, HFS+, APFS, MFS and ext. The Amiga's, SGI's and Sun's partition maps and the other file systems in `volume.rs` are wired in and have not met a real disk here. Anything else is returned as unparsed.
- A cue sheet is not read: a `.bin` is told apart by its sectors, so two sound tracks after each other are one. An image is only looked at under the names in the built-in rules.
- The web pages do not show yet what is inside an image or archive; `nasdedup-hub show contents FILE` does.
- **The cost of this choice:** the port has to be kept in step with rusty-backup by hand each time the pin moves, and the probe order matters. The risk is drift, not build trouble.
- The checkout is on an unpushed branch (`totalimage-gap-audit`, 19 or more commits ahead of `origin/main`, with uncommitted edits, and being worked on during this session). The pin is `origin/main` at `ddd6c98f`, so drivers added on that branch are out of reach until it is pushed.

### 3b. Windows MSVC builds of C dependencies - fine so far

SQLite (bundled), liblzma and libzstd all build and link on `x86_64`, `i686` and `aarch64` MSVC with nothing but the Visual Studio Build Tools. No CMake, no vcpkg. The libz-ng-sys / CMake problem rusty-backup hit does not arise because flate2 is on its pure-Rust backend. Risks that remain:

- Any future dependency that wants CMake or NASM (the `image` crate's `rav1e`, for one) reopens this. Check with `cargo tree -e build` before adding.
- libchdman (rusty-backup's `chd` feature) is a downloaded prebuilt archive, not a source build. It was not tried here.

### 3c. Index size is above the brief's estimate

The 141,000-file test scan produced a 56 MB database: about 330 bytes per entry row including indexes, against the brief's planning figure of 250. Most of those rows were level 1 (no hash). Measure again on the first NAS share before indexing the computers; `file_id` as hex text and the five indexes are the first things to look at.

### 3d. NAS throughput is unmeasured

The local figure (about 83 MB/s hashed, NVMe, 4 threads) says nothing about a Celeron over spinning disks. Milestone 2 measures it.

### 3e. Licence

The applications are AGPL-3.0 (`LICENSE`); any crate split out for others to use is MIT: set `license = "MIT"` on a crate when it is published. `nasdedup-imageopen` is ported from rusty-backup's AGPL application, so it stays AGPL unless its owner relicenses that code.

### 3f. The privilege model is untried on the NAS

[docs/security.md](docs/security.md) says root in the container with `CAP_DAC_READ_SEARCH` and read-only mounts reads every file past Synology's ACLs. That is from documentation, not from a run on the DS920+. Milestone 2 tries it; `docker/compose.yml` does not drop capabilities yet.

---

## 4. Open items from the brief

- Default quarantine holding period (suggested 14 days) - phase 3.

## 5. Open under the plan's decisions

Most were settled on 2026-12-22; see docs/PLAN.md, "Settled on 2026-12-22". Still open:

- **Handler isolation:** built for the handlers in this repo (docs/security.md, layer 3). Open:
  - The sandbox call used on macOS is deprecated. macOS enforces no memory limit; the scanner checks every 50 ms and ends a helper that holds too much, which may be some hundred MB over by then.
  - Not tried in the hub's container or on the NAS, whose kernel is old. The list of allowed system calls is exercised in CI on x86_64 and ARM, glibc and musl.
  - Outside programs still run with the agent's rights.
  - Landlock is not used; the filter already refuses every call that opens a file.
  - A handler that keeps reading without end counts as alive. There is no limit on the time one file may take.
- **One read per file:** done for tar, compressed files and LHA: the scanner hashes and passes the same bytes to the helper. The hash stays on the scanner's side, so a fooled parser cannot pass one file off as another. What is left:
  - ZIP, 7z and RAR need to jump around in the file: after the hashing read, their directory is read, and any archive inside them that has to be opened. Discs, disk images, music and documents are read again as far as needed: a song whole, up to 20 minutes, all text of a document.
  - A CAB is still read twice in full, and so is a file for an outside program, which gets a copy.
  - An archive with the same size and first MiB as one already seen in the scan is hashed first; if it turns out to differ, it is read again.
  - Not measured on the NAS. On this PC a 2 GB tar took 1.9 s instead of 2.6 s with the file in the system's cache, which hides most of the gain.
- **Duplicate reports, first version** (`nasdedup show duplicates`, `show extracted`). Open:
  - Copies are only known within one database; across computers they need the hub (milestone 5).
  - The reference report covers one database. It does not say yet which of the files it lacks are on another *computer*, or sum them by user.
  - `compare` was tried on part of one real share; its three reads per file take about a second there, so a share with very many files of equal size takes hours. The largest come first, and it carries on where it stopped.
  - Shares of one server count as one disk when they report the same capacity. Two volumes of exactly the same size on one NAS would wrongly count as one, and a server scanned under two names (`nas`, `nas.local`) counts as two.
  - A file only seen by a quick scan has no detected type until it is hashed or changes.
  - The app compares files of every size; only the command line has `--min-size`.
  - Files the rules exclude are not in the index, so two folders called the same may differ in those. The help text says so; phase 3 must look at the disk.
  - A folder with a link, a placeholder, a tagged file or a file whose contents were not read is not compared as a whole; its files are.
  - An archive counts as unpacked when its files are anywhere on disk. Links and empty files inside it are not looked for, and members with only a CRC32 are matched by size and CRC32.
  - Only what is on one disk only can be saved as CSV.
- **A crash of the hub on the user's NAS** (2026-12-26), seen while it looked for siblings and not explained: its log went with the container. On a made-up index of 4.3 million files all steps after a scan took at most 683 MB on Windows, but that has no songs, pictures or archives in it. The next one is in `data/logs`.
- **Damaged files** (`core/src/recheck.rs`). A file written, scanned, and written again with the same size within one tick of the file system's clock (16 ms on NTFS, 2 s on FAT) keeps its dates, so a scan takes it for unchanged and a recheck for damaged.
- **Looking through extra copies** (`controller/src/found.rs`). Open:
  - At most the 200,000 largest files of a view are read; the page says so. Not measured on the NAS.
  - "All your computers" in the apps has the detailed pages, not these views of the hub's files.
  - A `.bin` counts as a disk image, whatever it is.
  - "Looks organized" goes by how copies are spread over folders, not by what folders are called.
- **The hub's container** (`docker/`, `nasdedup-hub serve`). Open:
  - The hub only scans its own machine. Receiving and the central index are milestone 5. The web console shows this one index; choosing which scan's problems to list, search, and export are not there yet.
  - CI runs `docker/compose.yml` in Docker (`docker/hub/try-compose.sh`). It has not scanned on a NAS yet. Unknown there: the kernel's age, an older Docker's own system call filter on top of ours, and how DSM shows the volume in a container. CI scans a Btrfs volume laid out like one (`core/tests/btrfs.rs`).
  - A bind mount is read-only only at its top before Linux 5.12: what is mounted inside `/volume1` (an open encrypted share) may be writable in the container.
  - A subvolume inside a share is listed and not entered.
  - No check that the program is alive beyond the container's own restart.
  - The report is not sent anywhere; it is a file in the data folder.
  - The Windows service and the systemd unit (milestone 8) can use the same command and do not exist yet.
- **Findings of the review** that are not fixed: [clanker/REVIEW.md](clanker/REVIEW.md), "Still open".
