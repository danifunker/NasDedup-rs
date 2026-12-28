# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

NasDedup-rs is a cross-platform Rust system that indexes every file on a home network (two Macs, a Windows PC, a Linux PC and a Synology DS920+), including the contents of archives and disk images, to find exact and near-duplicate files and recommend space savings. Each computer runs an agent that scans into its own SQLite database and syncs deltas to a hub, which runs in Docker on the NAS and holds the only cross-machine index.

The requirements live in [docs/BRIEF.md](docs/BRIEF.md) and are the source of truth; where the brief says `survey`, read `nasdedup`. The milestone plan and what each milestone must prove is [docs/PLAN.md](docs/PLAN.md). Open work is tracked in [OUTSTANDINGWORK.md](OUTSTANDINGWORK.md).

It is built the way [rusty-backup](../rusty-backup) is built (workspace layout, CLI grammar, JSON envelope, exit codes, CI shape, comment rules), and reads disk images by linking rusty-backup's crates, never by running `rb-cli`.

## Hard rules (binding, every session)

**Read [CONTRIBUTING.md § Hard rules](CONTRIBUTING.md#hard-rules) before changing code.** In short:

- **Phases 1 and 2 never modify a scanned file.** Files are opened read-only. No code path in `nasdedup-core`, `nasdedup-handlers` or the scan side of the agent may create, write, rename, truncate, delete or set times on anything under a scan root. Nothing deletes anything until phase 3, and then only the agent on the machine that holds the file.
- **Never follow a symlink, junction or mount point** during a walk, and **never read a cloud-only placeholder** (iCloud, OneDrive). Both are recorded and skipped.
- **Rows are ended, never deleted.** A missing or changed file gets `deleted_in_scan` and an `end_reason`; `entries` only grows. A folder whose listing failed is marked incomplete and nothing under it is ended.
- **Pure Rust first.** A C dependency needs a reason, a cargo feature if it can fail to build somewhere, and a green build on all three Windows MSVC targets. FFmpeg and 7-Zip are external programs only; never link `ffmpeg-next` or `compress-tools`.
- **Every handler streams.** Memory is bounded by a block or a member's metadata, never by the size of a file or archive. Spill to a temp folder only when a format needs seeking, inside the scratch budget.
- **Every estimate carries how it was made** (a low and high figure and the method), and a handler error becomes a note on that entry, never a failed scan.
- **rusty-backup types stay inside `nasdedup-imageopen`.** Everything else uses that crate's own types, so it can be swapped for rusty-backup's crate without touching a caller.
- **Do not modify `../rusty-backup` from this repo.** If its crates cannot do something, stop and write down the smallest change needed (see [docs/rusty-backup-dependency.md](docs/rusty-backup-dependency.md)).

## Build Commands

```bash
cargo build --workspace              # Debug build of nasdedup and nasdedup-hub (version: x.y.z-dev)
cargo build --workspace --release    # Release build (version from Cargo.toml or RELEASE_VERSION env)
cargo run -p nasdedup-agent -- scan --path <dir>     # Run the CLI
cargo run -p nasdedup-win32          # The Windows app
cargo run -p nasdedup-appkit         # The Mac app; build nasdedup-agent as well, whose program it needs
cargo run -p nasdedup-gtk --features app             # The Linux app; needs libgtk-4-dev and libadwaita-1-dev
cargo test --workspace               # All tests
cargo test -p nasdedup-core --test scan_delta        # The delta-scan acceptance tests
cargo test test_name                 # Single test
cargo fmt --all --check              # Check formatting
cargo clippy --workspace --all-targets -- -D warnings   # Lint, warnings denied
python scripts/sample-nas.py         # Run the hub on a small made-up NAS and check what it finds (--full reads everything)
python scripts/nas-test-set.py       # Download and build NASTest/, about 1 GB of real files in every format (needs ffmpeg, rb-cli, chdman)
bash scripts/check-boundaries.sh     # Layer rules: shell -> controller -> core
cargo run -p nasdedup-agent --example generate_cli_docs   # Regenerate docs/cli-reference.md
```

The rusty-backup crates are a pinned git revision in the root `Cargo.toml`. To build against the checkout beside this repo instead, copy `.cargo/config.toml.example` to `.cargo/config.toml` (gitignored) and do not commit the `Cargo.lock` that results.

## Build Infrastructure

### Versioning
- `crates/nasdedup-agent/build.rs` bakes `APP_VERSION`: `RELEASE_VERSION` when CI sets it, else the Cargo version.
- Debug builds: `{version}-dev` (e.g. `0.1.0-dev`).
- CI uses date-based versions: `YYYY-MM-DD-HH-MM` (UTC).

### CI/CD Pipeline
- GitHub Actions workflow: `.github/workflows/release.yml`. Every target builds and tests on every push, from the first commit, because the C dependencies are the likeliest thing to break on one platform.
- Windows: `x86_64`, `i686` and `aarch64` `-pc-windows-msvc`. macOS: `aarch64` and `x86_64`, joined into one universal binary with `lipo`. Linux: `x86_64` and `aarch64`, gnu and musl. Hub: a `linux/amd64` Docker image, run with `docker/compose.yml` and, on main, published as `ghcr.io/danifunker/nasdedup-hub`.
- A push that touches only `docs/` or `.md` files runs nothing.
- Runners are pinned (`ubuntu-24.04`, never `ubuntu-latest`), as in rusty-backup: the label decides the glibc floor of the gnu binaries.
- Installers (`installer/README.md`): Inno Setup, a signed `.dmg`, `.deb`, `.rpm`, each installed and tried by CI. A push to main makes a prerelease of them.

## Architecture

One Cargo workspace; every crate is under `crates/` and uses the `nasdedup-` prefix.

Four decisions go beyond the brief and are recorded in [docs/PLAN.md § Decisions that change the brief](docs/PLAN.md#decisions-that-change-the-brief); read that table before designing anything that touches front ends, the network or the hub:

- **Model / controller / shell**, as in rusty-backup. `nasdedup-core` is the model; `nasdedup-controller` owns what the user is doing; the CLI, the web console and any desktop shell are shells over it and never name `nasdedup-core`. `scripts/check-boundaries.sh` enforces it. See CONTRIBUTING.md § Controllers.
- **Noise pairing, not HTTPS**, modelled on `../MiSTerKVMS` (`mkvm/src/secure.rs`).
- **Any node is an agent, a hub, or both.** Never write "the NAS" into code or schema: reports and rules speak of reference volumes, and there may be several NASes.
- **Disk images go through `nasdedup-imageopen`.**

- **`nasdedup-core`** - the schema and its numbered migrations (`migrations/*.sql`), the rules file, the scanner with delta scans, hashing, the platform layer, and the `Handler` trait. No CLI, no network.
  - `db.rs` - opens SQLite (WAL), applies migrations at start-up, refuses a newer schema.
  - `rules.rs` + `default_rules.toml` - path globs to scan levels, excludes, tags; versioned by content hash.
  - `scan.rs` - the walk and the delta decisions; its module header is the reference for how a delta scan decides. `scan/ahead.rs` looks at several folders at once.
  - `store.rs` - every SQL statement the scanner runs. Portable SQL only.
  - `volumes.rs` - known volumes, connected or not, permanent or removable. `query.rs` - read-only questions about past scans. `space.rs` and `flags.rs` - what is worked out after a scan.
  - `duplicates.rs` - the duplicate and unpacked-archive reports; its module header says how things are counted. `reference.rs` - what the reference set has already. Both stand on `tree.rs` (folders, disks, marks).
  - `siblings/` - archives, disks and folders that hold mostly what another does. Never counted as copies; `refresh` works them out after a scan and keeps them in `results`.
  - `sync/` - one machine's index in another's: what an agent sends (`outgoing.rs`) and how the hub stores it (`incoming.rs`). The module header is the reference; there is no network in it.
  - `alike.rs` - works out, after a scan, songs (`songs.rs`; `songs/compare.rs` judges two fingerprints, `song_pairs` keeps the result, `song_answers` the user's word), videos (`videos.rs`; `videos/rhythm.rs` compares two, `video_seen` keeps every pair from being compared twice), pictures (`photos.rs`; `photos/small.rs` compares two), documents (`documents.rs`) and what may be tidied up (`junk.rs`), each a list of its own that is never counted as copies. `sorting.rs` compares folders of songs, videos or pictures with others. Handler IDs `music`, `video`, `photo` and `document` are left out wherever archives are listed.
  - `steps.rs` - every step that works something out after a scan goes through `steps::attempt`, so that one the program does not survive is not tried for ever.
  - `lend.rs` - hands a borrowed reader to crates that want an owned one.
  - `whereabouts.rs` - where else the files of each computer are, one group per file; what the home screens show. Worked out after a scan and kept in `results`; the hub sends each computer its own part.
  - `cleanup.rs` - lists of files the user wants to be rid of, and which copy stays for each. Each goes for a `Reason`: an identical copy stays, another version does, or it is junk. Touches no file; `nasdedup_controller::script` makes a script of a list that the user runs, in PowerShell or bash, and `script/places.rs` says what each folder is called where it runs.
  - `figures.rs` - duplicates, unpacked archives and the reference set as the pages show them, counted once after a scan and kept: opening a page works nothing out.
  - `revisit.rs` - "Quick refresh files": looks whether listed files are still there, without a scan. `whereabouts::mend` then puts the lists right.
  - `recheck.rs` - reads a share of all files again every night and reports those the disk damaged (table `damage`). It never repairs one.
  - `search.rs` finds every copy of something by its name, `only.rs` what is on one disk only, and `peek.rs` opens one file of the index for a person to look at.
  - `compare.rs` - likely copies by size and samples, and confirming them. A likely copy is never treated as a certain one. `compare_and_open`, which the nightly rounds use, opens what it reads in full as a scan would.
  - `hash.rs` - SHA-256 + CRC32 + content sniff in one streaming pass.
  - `platform/` - **all** OS-specific code: `unix.rs`, `windows.rs`, behind `FileMeta` and `VolumeInfo`; `listing.rs` (a folder with all its files at once, where a system has that), `identity.rs` (volume IDs), `names.rs` (names that are not Unicode), `space.rs` (what each system knows about used space), `sync.rs` (cloud sync roots).
  - `handler.rs` - the trait handlers implement (`id`, `version`, `sniff`, `index`), `IndexCtx`, and the `Registry` a scan is given.
  - `contents.rs` - level 3: runs a handler, enforces the limits, opens archives inside archives through scratch. Knows no path and no database.
  - `helper.rs` - the confined process handlers run in, and what the scanner and it say to each other; `platform/confine/` starts it and takes its rights away. Every program that scans calls `nasdedup_controller::helper::run_if_helper()` first in `main`. A handler can open nothing: no files, no libraries loaded late, no threads.
  - `opener.rs` - the scanner's side: hands files to helpers, checks and stores the listings. A handler whose `streams()` is true is fed from the read that hashes the file; the hash is always made here, never by the helper.
- **`nasdedup-link`** - the encrypted connection between an agent and its hub (Noise), pairing and keys. Knows nothing of files or databases.
- **`nasdedup-controller`** - one controller per task (`scan`, `show`, `volumes`), and `app`, the desktop app's pages and commands over all three: actions in, effects out, slow work in a `job::Job`. `app/review.rs` has the list of files behind each line of it (a shell asks for one row at a time), and `files.rs` the jobs for it. `app/home.rs` has the setup and the home screen as a `Screen` any shell can draw; the detailed pages are behind Advanced. No clap, no toolkit, no printing.
  `found.rs` looks through what is there more than once, as pairs of folders, files or types, with what is left out and which folder's copies stay; the hub's `web/review.rs` and `app/review.rs` both draw it, and `nasdedup_core::views` stores the choices.
  `app/cleaning.rs` puts what a page found on cleanup lists, `lists.rs` does the same for the web, and `app/beside.rs` shows files beside each other. `share.rs` keeps a copy of the hub's index here and `app/everywhere.rs` shows it. `background.rs` checks every day while no window is open.
  `service.rs` runs scans on a schedule (`nasdedup service`, and `nasdedup-hub serve`, which is what `docker/compose.yml` runs) and `report.rs` writes what it found. Whatever fills a database takes `db::WorkLock` first, so only one scan or comparison runs into it.
- **`nasdedup-handlers`** - built-in handlers, each behind a cargo feature. Today: ZIP, tar (plain or compressed), single compressed files, 7z, RAR (listed by our own reader, unpacked by `rars`), LHA, CAB, StuffIt / Compact Pro / BinHex / MacBinary, CHD, discs (ISO 9660, UDF, raw sectors), and disk images and Mac archives through `nasdedup-imageopen`, then `external.rs` for programs the rules name, over the stream codecs (`gzip`, `bzip2`, `xz`, `zstd`). `media_stream.rs` counts pictures in MPEG streams, and `media_disc.rs` makes one look for a disc with a title for each film on it, beside its members. `media_music.rs`, `media_video.rs`, `media_photo.rs` and `document.rs` open no files: their `holds_files()` is false, and they give a `Look` (facts and a fingerprint) that `songs.rs`, `videos.rs`, `photos.rs` and `documents.rs` in core compare. A new file ending also has to be in `contents` in `default_rules.toml`, or the handler never sees it.
- **`nasdedup-imageopen`** - open a disk image, list its partitions, open a filesystem, walk its files. A **private stand-in** (`publish = false`) for routing that today lives in rusty-backup's application; it is replaced when rusty-backup has a crate for it. It is the only crate allowed to name a rusty-backup type, and none may appear in its public API. `volume.rs` holds the driver table; adding a filesystem is one row, in rusty-backup's probe order. See [docs/rusty-backup-dependency.md](docs/rusty-backup-dependency.md).
- **`nasdedup-agent`** - the `nasdedup` binary: CLI now, launchd / systemd / Windows service later. `src/cli/` mirrors `rb-cli`: `mod.rs` (the `Cli` and `Command` enums), `verbs/` (one module per verb), `output.rs` (the JSON envelope), `exit.rs` (the exit-code table), `logging.rs` (global flags).
- **`nasdedup-win32`** - the native Windows app (`nasdedup-app.exe`): a view over `nasdedup_controller::app`, using the `windows` crate. A stub elsewhere. It decides nothing: a label, key, column or enabled state belongs in `app.rs`, so the Mac and Linux apps have it too. The lines of a simple screen are in a window that scrolls (`scroll.rs`), so a screen may have any number of them. `NASDEDUP_THEME=dark` or `light` overrides the system's.
- **`nasdedup-appkit`** and **`nasdedup-gtk`** - the same for the Mac (AppKit through `objc2`) and Linux (GTK 4 and libadwaita through `gtk4-rs`, behind the feature `app`, since GTK is a library of the system). A new `AppEffect`, `Command` or `Page` has to be handled in all three; the matches have no `_` arm, so the compiler lists the ones that are missing. They are installed as `nasdedup-app`. On a Mac the confined helper is the `nasdedup` command beside the app (`nasdedup_controller::helper::program`). `scripts/mac-app-tour.sh` (in CI) and `scripts/linux-app-tour.sh` (on `try/**` branches) go through them and photograph them.
- **`nasdedup-hub`** - the one program on the NAS. `serve` scans the machine's own files on a schedule when it is given `--shares` or `--scan` (optional, reusing the agent's verbs and its own database), and with `--agents` receives the other machines' indexes, each into a database of its own; `src/store.rs` brings them together in `hub.db`, which holds nothing that cannot be made again. `serve --web` also shows the index in a browser and starts, stops and plans scans (`src/web/`): a shell over `nasdedup_controller::app::AppController::viewer` and `nasdedup_controller::control`, with no script. `src/logbook.rs` keeps a week of logs beside the index. `src/front.rs` runs the half that is on the network as a process shut in an empty folder; it must never be given a file, a path or a secret. `docker/` has the container setup and its README.

### Data model

The same schema runs in every agent and in the hub. Content is stored once per hash and entries point at it; directory paths are interned in `dirs` and an entry holds a `dir_id` and a name. One `entries` row is one version of one path: it is live while `deleted_in_scan IS NULL`. See `migrations/0001_init.sql` and docs/BRIEF.md § Data model. New tables arrive as new numbered migrations; never edit a shipped one.

### Key Design Patterns

- **Scan levels** - 0 rollup, 1 metadata, 2 hash, 3 contents. A directory's level is inherited; the last matching rule wins. `contents` globs in the rules raise a hashed file to 3, so an archive in a level 1 build tree stays closed.
- **Delta scans** - compare size, mtime, ctime and file ID with the stored row; reuse a hash across a rename or hard link by file ID; write one transaction per directory.
- **Stopping and yielding** - a scan stops through `ScanMonitor`; the CLI turns Ctrl-C into the controller's cancel. Scan threads lower their own priority, never the process's.
- **Volume identity** - volumes are keyed by their own ID (NTFS or FAT serial, filesystem UUID, share name), not by machine; see `platform/identity.rs`. Paths are stored relative to the volume, not the mount: two shares of one Btrfs volume share an ID and differ by `VolumeInfo::prefix`.
- **Removable by default** - a volume is removable until `nasdedup mark` makes it permanent. Absent, it is "not connected" or "missing", and nothing on it is ended.
- **Members belong to content, not to paths** - a container's member listing is stored once per content hash (`containers`, `members`). An inner archive is a member whose content hash has a `containers` row of its own.

### Platform-Specific Concerns

- Windows: one handle per path, opened with no access rights, gives the file index, link count, ChangeTime and allocated size without recalling a placeholder. Reparse points are reported as links and never crossed.
- Linux: files are opened with `O_NOATIME` where permitted so a scan does not touch access times. Volume UUIDs come from the filesystem itself (an ioctl, which works in containers), else from `/dev/disk/by-uuid`.
- macOS: `SF_DATALESS` marks iCloud placeholders. Volume UUIDs come from `getattrlist`. The System and Data volumes share a device number, so folders are told apart by file system ID.
- NTFS updates a directory's times in its parent's listing lazily; tests that compare trees must stat each path, not trust the listing.

## Development Guidelines

- **CLI grammar.** Check `nasdedup --help` and [docs/cli-reference.md](docs/cli-reference.md) before adding a verb or flag. Every verb takes `--format json` and returns the envelope in `cli/output.rs`; every failure maps to a code in `cli/exit.rs`. Logic lives in `nasdedup-core` and its controller, never in a verb module.
- Use streaming I/O with large blocks (64 KiB - 1 MiB); never load a file or archive into RAM.
- Use `Result<T>` and `?` throughout; `anyhow` in the binaries, and a marked error (`error::not_found`, `error::refused` in core) where a script should be able to tell.
- Keep SQL portable (INTEGER / TEXT / BLOB, `ON CONFLICT`, no SQLite-only functions) so Postgres can replace SQLite later.
- **Comments in `.rs` files are one line - two at the absolute most.** Longer explanations go in the module's `//!` header or a `docs/` page. Say why, not what. See CONTRIBUTING.md § Comments.
- **No Unicode glyphs in CLI text or log messages.** Plain ASCII: `OK`, `Warning:`, `->`.
- **Every new behaviour gets a test that names the acceptance check it covers**, in `crates/*/tests/`. Scanner tests build a temp tree, scan, change it, and rescan.

### Pre-commit documentation sync

The pre-commit hook (`.cargo-husky/hooks/pre-commit`) runs `cargo fmt`, `cargo clippy -D warnings`, and regenerates `docs/cli-reference.md` when the CLI changed. Before staging a user-facing change, also check:

- [ ] A new verb, flag or exit code - `docs/cli-reference.md` regenerated, `cli/exit.rs` is the only copy of the table?
- [ ] A schema change - a new numbered migration, never an edit to an old one?
- [ ] A new handler or C dependency - behind a cargo feature, listed in `nasdedup-handlers::compiled_features`, built by CI on every target?
- [ ] A milestone's acceptance check now passes - ticked in `docs/PLAN.md`, and the item removed from `OUTSTANDINGWORK.md`?
- [ ] A new build target or CI job - row added to the matrix in `docs/PLAN.md` § Build targets?
