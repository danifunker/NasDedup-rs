# Storage survey platform: coding agent brief

Dec 22, 2026 · @Dani

## Goal and context

Build a cross-platform Rust system that indexes every file on the home network, including the contents of archives and disk images, so space can be recovered on the computers safely. The Synology NAS is the reference set: the main question for any file on a computer is whether a verified copy already exists on the NAS. The NAS also holds duplicates of its own; they are reported from phase 1 and can be cleaned up in phase 3, always keeping at least one NAS copy.

- **Repo:** a new repository named `NasDedup-rs`; crates use the `nasdedup-` prefix and the CLI is `nasdedup` (read `survey` names elsewhere in this brief as `nasdedup`). Depends on rusty-backup’s workspace crates; does not shell out to `rb-cli`.
- **Machines:** two Macs (Apple Silicon and Intel), one Windows PC, one Linux PC, and a Synology DS920+ (x86-64 Celeron, Btrfs volume, Docker available).
- **First index:** `/volume1/Media`, `/volume1/Software` and `/volume1/ConsoleGames` on the NAS, then the computers.
- **Content:** vintage disk images and ISOs (many near-duplicates differing by a few files), console games, compressed archives, audio, video, and large build trees from FPGA and emulator development.
- **Principles:** read-only until phase 3; nothing deleted without a fresh hash check of the copy that stays; every estimate labelled with how it was made.

## Scope and phases

Three phases, each usable on its own; phases 1 and 2 never modify scanned files.

| Phase | Delivers | Modifies files |
| --- | --- | --- |
| 1. Index | Hub in Docker on the NAS; agents for macOS, Windows, Linux; scan levels and delta scans; hashing; archives and disk images indexed to file level; exact-duplicate reports within each computer, within the NAS and across both; file-level similarity for archives and disk images, ignoring volatile files; “already on NAS” reports; per-volume, per-user and snapshot space accounting; web console (read-only) | No |
| 2. Analyse | Audio and video matching (fingerprints, frame hashes, thumbnails); chunk-level similarity for disk images and any large file; quality ranking; savings recommendations with estimates | No |
| 3. Clean up | Cleanup plans built in the console; agent-side verification; quarantine with restore; purge after a holding period; covers the NAS as well as the computers | Yes, only by the agent on the machine or NAS that holds the file |

**Out of scope:** Btrfs block-level deduplication of the whole NAS volume (DSM’s feature or third-party scripts), and performing re-encodes or conversions (phase 2 only recommends them). Design the schema so these can be added later without a migration that rewrites the core tables.

## Architecture

One Rust workspace builds an agent for each computer and a hub that runs in Docker on the NAS. Agents scan into their own SQLite file and sync changes to the hub, which holds the only cross-machine index.

*Diagram: Each computer scans locally; the NAS hub holds the shared index (architecture · 4 agents, 1 hub)*

+ Mac (Apple Silicon) · Agent with local SQLite
+ Mac (Intel) · Agent with local SQLite
+ Windows PC · Agent with local SQLite
+ Linux PC · Agent with local SQLite
+ Hub: Docker container on the DS920+
  + Ingest API · Batches from agents
  + NAS agent · Read-only /volume1 scan
  + Central index (SQLite) · Every machine's files, archives and images
  + Analysis jobs · Dupes, matches, savings
  + Web console · Opened in your browser
+ Agents push changes since their last sync over HTTPS; each keeps working while the hub is unreachable.
+ Ingest API → Central index (SQLite)
+ NAS agent → Central index (SQLite)
+ Central index (SQLite) → Analysis jobs
+ Central index (SQLite) → Web console
+ Mac (Apple Silicon) — Mac (Intel), Windows PC, Linux PC

The hub’s NAS agent is the same scanner as the computers’ agents, run inside the container against the shares mounted read-only. Phase 3 adds a separate, opt-in read-write mount used only to carry out approved plans.

- **Workspace crates:** `survey-core` (schema, scanner, handler trait, hashing), `survey-handlers` (built-in handlers behind cargo features), `survey-agent` (CLI and service), `survey-hub` (ingest API, central index, analysis jobs, console).
- **Agent:** runs as a launchd daemon, a Windows service or a systemd unit, and as a one-shot CLI (`survey scan --path <dir>`). Answers local questions from its own database while the hub is unreachable.
- **Sync:** the agent pushes batches of changed rows keyed by agent ID, scan ID and sequence number. The hub acknowledges the highest sequence stored, so a retried batch is harmless. Transport is HTTPS with zstd-compressed JSON or MessagePack.
- **Enrollment:** each agent enrolls once with a token issued in the console; later requests use a per-agent credential.
- **Hub:** `axum` HTTP server; central SQLite in WAL mode with one writer task. Keep the SQL portable so Postgres can replace SQLite later. Hub data lives in a Docker volume such as `/volume1/docker/nasdedup`, which the NAS agent excludes.
- **Console:** web UI served by the hub, login required, read-only in phases 1 and 2.
- **Identity:** volumes are keyed by their own ID (filesystem UUID, Windows volume serial, APFS volume UUID), not by machine, so an external drive is recognised on any computer.

## Scanning

Every path gets a scan level from a rules file; a delta scan re-hashes only what changed, and a folder’s results are trusted only when its walk finished without errors.

| Level | Records | Default for |
| --- | --- | --- |
| 0: Rollup | Total bytes and file count per folder | `C:\Windows`, `/System`, `/Library/Caches`, app bundles, package caches |
| 1: Metadata | Path, size, mtime, ctime, file ID, owner, detected type | Build trees (`target/`, `node_modules/`, Quartus `db/` and `output_files/`), VM folders |
| 2: Hash | Level 1 plus SHA-256 of the whole file (and CRC32 when a handler needs it) | User folders, Downloads, the three NAS shares |
| 3: Contents | Level 2 plus everything inside the file, via handlers | Archives, disk images, optical images, media |

**Rules file** (TOML, per agent, editable in the console later): path globs mapped to a level, excludes, and “intentional duplicate” tags with a reason. Rules are versioned and every scan records which version it used.

**Expansion flags** on level 0 folders (shown in reports, never acted on automatically):

- at least 2% of the volume’s capacity;
- among the 20 largest rolled-up folders on that volume;
- grew by more than a set amount or percentage since the previous completed scan.

**Delta scans:**

1. Walk the tree and compare path, size, mtime, ctime and file ID with the last completed scan.
2. Unchanged files keep their hash. A new path with the same file ID, size and mtime is a rename and keeps its hash.
3. Changed or new files are hashed; containers are re-indexed only when their hash changes.
4. Missing files get `deleted_in_scan` set, never a row delete, so any two scans can be compared.
5. A folder whose walk hit errors (permission denied, unmounted, I/O error) is marked incomplete, and nothing under it is marked deleted.
6. `survey scan --path <dir>` rescans one subtree, for checking a cleanup.
7. `survey scan --verify` re-hashes a sample or all of level 2+ files to catch silent changes.

**Safety and load:** never cross mount points unless a rule says so; never follow symlinks or junctions; never read cloud-only placeholders (iCloud, OneDrive) or trigger their download; run at low CPU and I/O priority; resumable after interruption.

**NAS excludes:** `#snapshot`, `#recycle`, `@eaDir`, `@tmp`, `.SynologyWorkingDirectory`, and the hub’s own data folder.

**Users:** record the owner of every file (Unix UID resolved to a name; Windows owner SID resolved to an account) and roll up usage per user profile. Scans need admin rights, and Full Disk Access on macOS; every path that could not be read is listed in the scan report.

**Space accounting per volume:** capacity, used and free from the OS, compared with the sum of scanned bytes. The difference is reported with what the agent could find about it:

| Platform | Also collect |
| --- | --- |
| Windows | Shadow copy storage (`vssadmin list shadowstorage`), page file, hibernation file, `Windows.old`, Recycle Bin per user |
| macOS | Local Time Machine snapshots (`tmutil listlocalsnapshots /`), APFS purgeable space, Trash per user; count APFS clones once |
| Linux | Btrfs or LVM snapshots when present, Docker data size, Trash per user |
| NAS | Btrfs snapshot list and, if quotas are on, their exclusive sizes; `#recycle` size |

Hard links are counted once everywhere. Report allocated size beside logical size so sparse files and compression don’t mislead.

## Content handlers

Every file type is read by a handler behind one trait; containers recurse, so a file inside a ZIP inside a CHD is an entry with a chain of parents, and every report treats it like a file on disk.

**Handler trait (sketch):**

```rust
trait Handler {
    fn id(&self) -> &'static str;          // "zip", "rb-disk", "symphonia"
    fn version(&self) -> u32;              // bump to force re-indexing
    fn sniff(&self, head: &[u8], name: &str) -> Confidence;
    fn index(&self, src: &mut dyn ReadSeek, ctx: &mut IndexCtx) -> Result<()>;
}
// IndexCtx: emit_entry(meta) -> EntryId, emit_child_stream(entry) for recursion,
// emit_media(info), emit_fingerprint(kind, bytes), emit_note(warning), budget checks
```

Type detection is by content (`file-format`), with the extension only as a tiebreaker. Each indexed entry records the handler ID and version, so a newer handler re-indexes only what it covers.

| Type | Handler | Records |
| --- | --- | --- |
| ZIP | `zip` / `rawzip` | Each member’s path, size, stored CRC32, mtime; content hash on demand. Match “already extracted” by size and CRC32 first, then confirm with a full hash of the extracted file |
| 7z | `sevenz-rust2` | Same as ZIP, using 7z’s stored CRC32 |
| RAR | `unrar` (optional cargo feature, RAR licence) | Same, using stored CRC32 or BLAKE2 |
| tar, gz, xz, zst, bz2 | `tar`, `flate2`, `liblzma`, `zstd`, `bzip2` | No stored checksums: stream-decompress once and hash each member |
| LHA, CAB | `delharc`, `cab` | Members and stored CRCs |
| StuffIt, BinHex, Compact Pro | rusty-backup `arc-mac` | Members with data and resource forks |
| Hard disk images, floppies, VM disks, CHD | rusty-backup crates (`disk-core`, `part-tables`, `dsk-*`, `fs-*`) | Container, partition map, each partition, each filesystem, each file with data fork, resource fork, type and creator codes, permissions |
| Optical images (ISO, BIN/CUE, CHD) | rusty-backup `optical` module (`opticaldiscs`) | Every filesystem on a hybrid disc, each file with both forks |
| Audio | `symphonia`, `lofty`, `rusty-chromaprint` | Codec, sample rate, bit depth, bitrate, duration, tags; Chromaprint fingerprint (phase 2) |
| Video | `mp4parse`, `matroska-demuxer`; external FFmpeg handler for decoding | Container, streams, codecs, resolution, frame rate, bitrate, duration, HDR flags; frame hashes and thumbnails (phase 2) |
| Images | `image`, `image_hasher`, `nom-exif` | Dimensions, EXIF date and camera; perceptual hash (phase 2) |
| Anything else | none | Level 2 record; listed in large-file reports by size and type |

**Disk images in detail:**

- Hash the raw container, the decoded logical image, each partition’s raw bytes, and every file. Store all four so the same image in raw, CHD and zipped form is recognised as one.
- Hash the boot blocks and partition-map area separately; identical files with different boot data are not interchangeable.
- A partition no filesystem crate can parse is stored as `unparsed` with its raw hash and chunk list (see Analysis), and is never called a duplicate on the strength of file contents.
- Link the rusty-backup crates directly. If the main `rusty-backup` crate cannot be built without its GUI dependencies, add a small crate in rusty-backup that exposes “open any image, list partitions, open a filesystem” and depend on that; keep the change minimal.

**Limits for every container:** maximum nesting depth (default 8), maximum expanded bytes per container and per scan, a compression-ratio cap against archive bombs, and a scratch-space budget. Prefer streaming; spill to a temp folder only when a format needs seeking. A handler error becomes a note on that entry and never stops the scan.

**External handlers:** a program listed in the agent’s config, declared with the types it handles, its version and a timeout. The agent passes a path (or a stream on stdin) and reads one JSON object per line on stdout: entries, media info, fingerprints, thumbnails as file paths, notes. Used for FFmpeg/ffprobe (video decoding, DVD and Blu-ray main-title extraction) and 7-Zip as a fallback for formats nothing native reads. The platform must work fully, minus those features, when no external handler is installed.

## Data model

The same schema runs in every agent and in the hub; the hub’s copy adds the agent ID to each key. Content is stored once per hash, and entries point at it.

| Table | Key | Holds |
| --- | --- | --- |
| `machines` | machine ID (UUID) | Hostname, OS, architecture, agent version, enrollment |
| `volumes` | volume ID (filesystem UUID or serial) | Label, filesystem, capacity, used, free per scan; last machine seen on |
| `scans` | scan ID | Volume, start and end, rules version, status, error count, completed flag |
| `entries` | entry ID | Parent entry (null for a file on disk), volume, path, kind (file, dir, partition, member), size, allocated size, mtime, ctime, file ID, owner, detected type, content hash, CRC32, first and last scan seen, deleted-in scan, handler ID and version, rollup bytes for level 0 |
| `content` | SHA-256 | Size, detected type, first seen; one row per distinct content |
| `containers` | entry ID | Container format, partition scheme, partition index and type, filesystem, boot-area hash, decoded-image hash |
| `media` | content hash | Container, codecs, duration, resolution, frame rate, bitrate, sample rate, bit depth, HDR, tags |
| `fingerprints` | content hash, kind, window | Chromaprint, frame-hash sequence, perceptual image hash |
| `chunks` | content hash | One compact blob per content: sorted 8-byte FastCDC chunk hashes, plus a bottom-k sketch for candidate search |
| `thumbnails` | content hash, position | Stored WebP file name, position in the file |
| `rules`, `tags` | ID | Scan-level rules, intentional-duplicate tags and their reasons |
| `space` | volume, scan | Space accounting from the Scanning section |
| `recommendations` | ID | Kind, target entries, estimated bytes saved (low, high), method, confidence, status |
| `plans`, `plan_items` | ID | Phase 3: cleanup plans, each item’s action, the copy kept, verification results |

**Indexes that matter:** `entries(content_hash)`, `entries(volume, path)`, `entries(size, crc32)` for archive matching, `entries(parent)`, `media(duration)`.

**Thumbnails** live as files in the hub’s data volume, named by content hash and position, not as database blobs.

**Migrations** are numbered SQL files applied at start-up by both agent and hub; the sync protocol carries the schema version and refuses a mismatch.

**Members belong to content, not to paths.** The listing of everything inside an archive or disk image is stored once per container content hash. Ten copies of the same image add ten small `entries` rows that point at one member listing; only images that actually differ add a second listing.

### Index size

Everything nested is indexed by default, down to files inside images inside archives, because similarity needs the member lists. These are planning estimates, to be replaced by measurements from the first NAS share.

| Part | Assumption | Rows | Approx. size |
| --- | --- | --- | --- |
| Files on the NAS shares | 1 million files | 1M | 0.25 GB |
| Files on the four computers | 1 million each | 4M | 1 GB |
| Members inside distinct archives and images | 2,000 distinct containers, 5,000 members each | 10M | 2.5 GB |
| Chunk lists | 2 TB of images and large files, 64 KiB average chunk, 8 bytes per chunk | 32M hashes in blobs | 0.25 GB |
| Fingerprints and media info | 20,000 audio and video files | small | under 0.1 GB |
| Thumbnails (files beside the database) | 10,000 videos, 5 images of about 20 KB | 50,000 files | 1 GB |

About 250 bytes per entry row including indexes assumes paths are stored as a directory table plus a name, not a full path string per row. Expected total: roughly 5 GB, and tens of GB only if very large member sets (ROM sets, source trees) are expanded in many distinct containers. Per-container member caps and level rules keep that in check.

## Analysis

Analysis runs on the hub and only writes reports and recommendations; every estimate carries a low and high figure and the method behind it.

### Phase 1 reports

- **Per file on a computer:** verified copy on the NAS, copy only on another computer, duplicated within this machine, or the only copy anywhere. Show reclaimable bytes per machine, volume, user and folder.
- **NAS duplicates:** files duplicated within one share or across `Media`, `Software` and `ConsoleGames`, grouped by folder, with the bytes a cleanup would free once snapshots holding them expire. Whole duplicated folder trees are reported as one item, not file by file.
- **Downloads:** files and archives in download folders that already exist elsewhere, including archives whose members all exist extracted (size and CRC32, then full hash).
- **Intentional duplicates:** tagged paths are listed separately and never counted as waste.
- **Large files and growth:** largest files and folders by type; space by last-modified month; folders that grew since the previous scan.
- **Rebuildable data:** build outputs, package caches and VM caches by rolled-up size, reported as their own category.

### Similarity

Most waste on the NAS is expected to be near-duplicates, not exact copies: the same disk image in several places with a different swap file, Desktop DB or log. Similarity is a core feature, computed from inside the files, and every container pair falls into one class:

| Class | Meaning | Phase |
| --- | --- | --- |
| Identical | Same decoded-image or content hash | 1 |
| Equivalent | Every file matches except volatile files | 1 |
| Superset or superseded | One contains all of the other’s files, or the same paths with newer versions | 1 |
| Similar | File or chunk coverage above a threshold, with the differing files listed | 1 for file coverage, 2 for chunk coverage |
| Unrelated | Below threshold | 1 |

- **Volatile-file rules:** a built-in, editable list of paths whose contents are expected to differ between otherwise-equal images, matched per filesystem: swap and page files (`pagefile.sys`, `hiberfil.sys`, `/private/var/vm/*`, Linux swap partitions), classic Mac `Desktop DB`, `Desktop DF` and `Desktop`, `.DS_Store`, `Thumbs.db`, logs and temp folders, Trash and Recycle folders. Differences there are shown but never change the class.
- **File coverage (phase 1):** the share of A’s file bytes, volatile files excluded, that exist with the same hash in B, per partition. Falls out of the member index, so it needs no extra reading.
- **Superseded:** same path in both, different hash, newer mtime in one. Reported as “A equals B plus these changed files”, with the list.
- **Chunk coverage (phase 2):** FastCDC chunks (average 64 KiB) of disk images, unparsed partitions and any large file over a size threshold, compared as sets. Catches near-duplicates that no handler can open, and large files that are not containers.
- **Candidate search:** each content’s chunk set and member set also get a bottom-k sketch (for example 256 hashes), so the hub finds similar pairs through sketch matches instead of comparing every pair.
- **Grouping:** related items cluster into a family shown as one row, with the best copy suggested (most complete, newest, fewest errors) and each member’s differences listed.

### Media matching (phase 2)

Each step runs only on pairs the previous step kept:

1. **Duration:** within 2% (configurable). For DVD and Blu-ray ISOs, use the main title’s duration from the external FFmpeg handler.
2. **Audio fingerprint:** Chromaprint of several windows per file, aligned by offset. Also matches the same music across FLAC, AAC and MP3.
3. **Frame sequence:** perceptual hash of one frame every 2 to 5 seconds, black bars cropped first, aligned by offset.
4. **Thumbnails:** WebP, about 320 px wide, at 10, 33, 50, 66 and 90% of the duration, for a person to confirm a match in the console.
5. **Quality rank:** resolution, bitrate, codec, bit depth and HDR for video; lossless before lossy, then bitrate, for audio. The console suggests the copy to keep; it never decides.

### Savings recommendations (phase 2)

A shared **compressibility probe** samples 64 random 1 MiB blocks (more for large files), compresses them with zstd and LZMA, counts all-zero blocks, and reports the ratio with a range. Recommendations use it where no format-specific estimate exists.

| Recommendation | Applies to | Estimate method | Caveats shown |
| --- | --- | --- | --- |
| Remove duplicate | Files with a verified copy elsewhere | Exact bytes | Copy location and when it was last verified |
| Clear rebuildable data | Build outputs, caches | Exact rolled-up bytes | Rebuild time; tagged as regenerable |
| H.264 to H.265 | H.264 video above a bits-per-pixel threshold | Heuristic range at first (commonly 25 to 50% smaller); optional measured mode encodes three 30-second samples with the external FFmpeg handler at your chosen quality and extrapolates | Lossy; HDR and Dolby Vision handling; skip files tagged as masters; CPU time estimate |
| DVD ISO to MKV | Video DVD ISOs with no matching MKV | Main-title bitrate and duration at the chosen target bitrate | Menus and extras lost unless kept; lossy |
| Optical image to CHD | ISO, BIN/CUE | Probe ratio | Only where the consumer supports CHD; a per-folder tag suppresses it |
| Hard disk image to CHD or trimmed image | Raw disk images | Free and zero space from the filesystem crates, plus probe ratio on used blocks | Consumer support; boot data kept byte-identical |
| WAV or AIFF to FLAC | Uncompressed audio | Heuristic range (typically 40 to 60% smaller), or probe on decoded samples | Lossless; tags carried over |
| Recompress archive | ZIP and tar with low ratio | Probe ratio against zstd or 7z | Compatibility of the new format |

No recommendation for already-compressed data (probe ratio near 1), lossy-to-lossy audio. Recommendations cover the NAS as well as the computers, since most media lives there. Recommendations are exported as CSV or JSON so an existing conversion pipeline (or Tdarr later) can consume them.

## Cleanup safety (phase 3)

The hub never deletes anything; it builds plans, and the agent on each machine verifies and quarantines before any permanent delete.

1. **Plan:** built and reviewed in the console. Each item names the file to remove and the copy being kept.
2. **Hub check:** the hub re-hashes the kept copy (on the NAS, or asks the agent that holds it) immediately before releasing the plan.
3. **Agent check:** the agent fetches the plan, confirms the target still matches its scanned size, mtime and hash, and re-hashes it.
4. **Dry run:** the default; shows exactly what would move and how many bytes.
5. **Quarantine:** the agent moves files to `_survey_quarantine/<plan id>/` on the same volume, keeping relative paths, and writes a manifest. `survey restore <plan id>` puts everything back.
6. **Purge:** after a holding period you choose, or on confirmation in the console, the agent deletes the quarantine folder and reports space actually freed.
7. **Rescan:** the agent rescans the affected paths; the console compares expected and freed bytes and explains a shortfall (snapshots, Recycle Bin, Trash, APFS clones).

**Hard rules:**

- Never remove the last verified copy; a plan item without a verified kept copy is rejected by both hub and agent.
- **NAS space:** removed files stay in Btrfs snapshots and `#recycle` until those expire, so a NAS plan shows the space freed now and the space freed after snapshot expiry separately.
- Never touch tagged intentional duplicates or paths outside the plan. On the NAS, a plan may only remove a file when another verified copy stays on the NAS itself; a copy on a computer does not count.
- Agents accept only plans signed by the hub they enrolled with, and only when the console session that approved them was an admin.
- Containers are removed only as a whole; the platform never edits inside an archive or disk image.

## Build targets and packaging

Every target below builds in CI from the first commit, because C dependencies (unrar, liblzma, zstd, bzip2) are the likeliest thing to break on one platform.

| Platform | Targets | Package | Runs as |
| --- | --- | --- | --- |
| macOS | `aarch64-apple-darwin`, `x86_64-apple-darwin`, joined into one universal binary with `lipo` | `.pkg` installing the binary and a launchd plist | launchd daemon; needs Full Disk Access, with setup instructions shown on first run |
| Linux | `x86_64` and `aarch64`, gnu and musl | `.deb` (`cargo-deb`) and `.rpm` (`cargo-generate-rpm`) | systemd unit |
| Windows | `x86_64-pc-windows-msvc`, `i686-pc-windows-msvc`, `aarch64-pc-windows-msvc` | MSI (`cargo-wix`) and a zip | Windows service (`windows-service`) running elevated |
| NAS hub | `linux/amd64` Docker image (DS920+); add `arm64` if free | Image plus a compose file for Container Manager | Container with the three shares mounted read-only and a data volume |

- **Signing:** macOS notarisation and Windows code signing are optional and need certificates; unsigned builds must still install and run.
- **Optional features:** `rar` (unrar, RAR licence) and `ffmpeg` (external handler support) are cargo features, on by default where they build.
- **One binary per platform** for agent and CLI; the hub is a separate binary in the container.
- **Known risk:** rusty-backup has hit MSVC build problems before (libz-ng-sys and CMake). Pin its git revision and build it on all three Windows targets early.

## Crate list

All of these were on crates.io as of this brief; check each one’s licence and maintenance before adding it, and prefer pure-Rust options.

| Area | Crates |
| --- | --- |
| Walking, parallelism | `ignore` or `jwalk`, `rayon`, `crossbeam-channel` |
| File identity, times | `file-id`, `filetime` |
| Fast NTFS scan (optional) | `mft`, `ntfs` |
| Hashing | `sha2`, `blake3`, `crc32fast`, `xxhash-rust` |
| Chunking | `fastcdc` |
| Database | `rusqlite` (`bundled`); keep SQL portable for a later move to Postgres |
| Type detection | `file-format`, `infer` |
| Archives | `zip`, `rawzip`, `sevenz-rust2`, `unrar` (optional), `tar`, `flate2`, `liblzma`, `zstd`, `bzip2`, `delharc`, `cab` |
| Disk and optical images | rusty-backup workspace crates by git; `chd` (pure-Rust CHD reader) if rusty-backup’s CHD path is not usable as a library |
| Audio | `symphonia`, `lofty`, `rusty-chromaprint` |
| Video metadata | `mp4parse`, `matroska-demuxer`; `ffmpeg-sidecar` for the external FFmpeg handler |
| Images | `image`, `image_hasher`, `nom-exif` |
| System info | `sysinfo` |
| Hub and sync | `axum`, `tokio`, `reqwest` (rustls), `serde`, `serde_json`, `rmp-serde` |
| Service wrappers | `windows-service`; launchd and systemd unit files |
| Packaging | `cargo-deb`, `cargo-generate-rpm`, `cargo-wix` |

**Avoid:** `compress-tools` (needs libarchive, breaks static and cross builds) and linking FFmpeg libraries directly (`ffmpeg-next`); run FFmpeg as an external program instead.

## Acceptance checks, risks and open items

The coding agent’s first deliverable is an implementation plan with milestones for phase 1; its first code milestone is the scanner and delta scans working from the CLI, with CI building every target.

### Phase 1 acceptance

- [ ] CI builds and tests all targets in the Build section, including the three Windows targets and the macOS universal binary.
- [ ] A level 2 scan of a test tree, rescanned after edits, renames and deletes, hashes only the changed files, keeps hashes across renames, and marks deletions without deleting rows.
- [ ] A scan with an unreadable folder marks it incomplete and reports no deletions under it.
- [ ] A ZIP whose members exist extracted elsewhere is reported as fully extracted, without unpacking the ZIP to disk.
- [ ] The same disk image as raw, CHD and zipped raw is recognised as one image; a copy with one changed file is reported as such, with the file named. Two copies that differ only in a swap file or Desktop DB are classed as Equivalent, and ten identical copies store one member listing.
- [ ] Totals match `du` (Linux, macOS) and Explorer (Windows) within hard-link and allocation differences, and the space report explains the gap on a volume with snapshots.
- [ ] Agent keeps scanning with the hub down, then syncs; a repeated sync batch changes nothing.
- [ ] Nothing on any scanned volume is modified, verified by comparing checksums of the test trees before and after.

### Phase 2 and 3 acceptance

- [ ] An MKV made from a DVD ISO’s main title is matched to that ISO; a FLAC and an AAC of the same album are matched track by track.
- [ ] Each savings recommendation shows a low and high estimate and its method; measured H.265 estimates land within the stated range on a test set.
- [ ] A cleanup plan refuses to remove a last copy, quarantines with a working restore, and reports freed bytes after the rescan.

### Risks to check early

- **rusty-backup as a library:** whether its crates build without GUI dependencies on every target; if not, a small “open any image” crate in rusty-backup.
- **NAS throughput:** the DS920+ CPU and RAM limit hashing and analysis; measure MB/s on the first share and size the scan schedule from it.
- **DVD and Blu-ray main titles:** depends on the external FFmpeg build having DVD and Blu-ray support; fall back to the longest title set found by parsing IFO files.
- **Cloud placeholders:** detect iCloud and OneDrive placeholders reliably on each OS so a scan never triggers downloads.
- **Index size:** archive and image members can multiply row counts; measure database size on the first share before indexing the computers.

### Open items

- Default handling of rusty-backup as a dependency: local path (`../rusty-backup`) during development, pinned git revision for CI and releases.
- Default quarantine holding period (suggest 14 days).
- Console login: local accounts in the hub, or behind the existing reverse proxy if there is one.
- Which external drives, if any, join phase 1.
