# rusty-backup as a dependency

NasDedup reads disk images, partition tables and filesystems by linking
rusty-backup's crates. It never runs `rb-cli`, and this repo never modifies
`../rusty-backup`. This page records how the dependency is wired and what was
found when it was first tried (2026-12-22, milestone 1).

## How it is wired

- The root `Cargo.toml` names each rusty-backup crate as a **git dependency at a
  pinned revision**. That is what CI and releases build.
- For local work against the checkout beside this repo, copy
  `.cargo/config.toml.example` to `.cargo/config.toml`. It `[patch]`es the git
  source to `../rusty-backup/crates/*`. The file is gitignored. While it is
  active `Cargo.lock` records path packages: do not commit that lockfile (CI
  runs `--locked` and would fail, which is the safety net).
- The crates are behind the `rb-disk` feature of `nasdedup-handlers`, which is
  on in every program since milestone 4 (2026-12-23).

Bump the pin by changing `rev` on every rusty-backup line in the root
`Cargo.toml` together, then `cargo update -p disk-core` and commit the lockfile.

## What was found

### The format crates are clean libraries

`disk-core`, `part-tables`, `dsk-*`, `fs-*` and `arc-mac` have no GUI
dependency and no C code. A probe crate depending on `disk-core`,
`part-tables`, `dsk-vm`, `dsk-floppy`, `dsk-apple`, `dsk-dmg`, `fs-pc`,
`fs-mac`, `fs-unix`, `fs-amiga`, `fs-apfs` and `arc-mac` resolves to about 55
packages, all pure Rust, and `cargo check` passes for
`x86_64-`, `i686-` and `aarch64-pc-windows-msvc`.

### The dispatch is not in any crate

"Open any image, list its partitions, open a filesystem" lives in the root
`rusty-backup` package: `src/model/source_reader.rs` (`open_read`),
`src/partition/mod.rs` (`PartitionTable::detect`) and `src/fs/mod.rs`
(`open_filesystem`, about 5,900 lines of routing). `crates/` holds the formats;
`src/` holds the glue. NasDedup needs the glue.

Depending on the root package works, with caveats:

- `default-features = false, features = ["pure-zstd", "tui"]` has **no** egui,
  eframe, rfd, winit or GTK in its tree, and `cargo check` passes on x64, x86
  and ARM64 Windows.
- Without `tui` it does **not compile on Windows**: `src/lib.rs` gates
  `pub mod update` on `gui`, `tui-update` or `tui`, but
  `src/os/file_assoc.rs` and `src/controller/app/mod.rs` use `crate::update`
  unconditionally under `cfg(windows)`.
- It is heavy: about 330 packages, including clap, rustyline, crossterm,
  ratatui, the `image` crate (which pulls rav1e), the `windows` crate and a
  `winres` build script. None of that is needed to read an image.
- It is AGPL-3.0; the format crates are MIT.
- CHD needs the `chd` feature, which downloads a prebuilt `libchdman` archive.
  The brief's fallback is the pure-Rust `chd` crate.

### The checked-out branch is not on the remote

At the time of the probe `../rusty-backup` was on `totalimage-gap-audit` at
`e03d3bc0`, 19 commits ahead of `origin/main`, with uncommitted changes that
were being edited while the probe ran (the x86 `cargo check` failed on a
half-finished edit in `fs-8bit` and passed when repeated, and the branch gained
a commit before the session ended). A git pin can only
name a pushed commit, so the pin is `ddd6c98f` (`origin/main`). Anything newer
is only reachable through the local path patch.

## Decision (2026-12-22): a private stand-in crate here

NasDedup does not wait for rusty-backup. The routing is ported into
`crates/nasdedup-imageopen` in this repo, on top of the format crates, and that
crate is replaced when rusty-backup has one of its own.

- **`publish = false`.** It is a stopgap, not a product.
- **The seam is its public API**: `ImageSource`, `read_partition_map`,
  `open_volume`, `Volume`, `VolumeEntry`. No rusty-backup type appears in a
  public signature, and nothing else in NasDedup may name a `disk_core`,
  `part_tables` or `fs_*` type. The swap is then a rewrite of that one crate's
  insides with no caller touched.
- **It is a port, not a fork.** Probes and their order are copied from
  rusty-backup's `detect_filesystem_type` at the pinned revision, and each
  filesystem is one row in the `DRIVERS` table in `volume.rs`. When the pin is
  bumped, diff rusty-backup's `src/fs/mod.rs` and `src/partition/mod.rs`
  between the old and new revision and carry over what changed.
- **Licence.** The ported routing comes from rusty-backup's AGPL application
  code, so this crate is AGPL like the rest of this repo, whatever the format
  crates' own licence.

### What the stand-in covers

| Area | Done | Still to port (milestone 4) |
| --- | --- | --- |
| Sources | Raw image file, bytes in memory, a lent reader; VHD, VHDX, VMDK, VDI, QCOW2, DMG, sparse images, 2IMG and DiskCopy 4.2 (`packed.rs`, our own). CHD (the pure-Rust `chd` crate) and compressed raw are handlers of their own | The gaps in OUTSTANDINGWORK.md |
| Partition schemes | MBR with logical partitions, GPT, APM, RDB, SGI, Sun, bare volume | NeXT, BSD, Atari, X68000, LVM; 4Kn sectors; rusty-backup's fuller superfloppy rules |
| Filesystems | The table in `volume.rs`: those of PCs, Macs, Unix, the Amiga and the Apple II that a disk image may hold | Those of floppies and 8-bit machines, one table row each |
| Mac archives | StuffIt, Compact Pro and MacBinary, over `arc-mac` (`mac.rs`), with plain types like the rest | StuffIt X, which `arc-mac` cannot read |
| Unknown content | Returned as `Unparsed` with a reason | (complete) |
| Forks and Mac codes | Forks are listed and hashed, checked on a real driver disk; the codes are carried in `VolumeEntry` | Store the codes |

Two deliberate differences from rusty-backup: the MBR type byte is recorded
but never used to pick a driver (detection is always by content), and an
unrecognised partition is `Unparsed` rather than opened with the carve view.

### When rusty-backup has its own crate

1. Add it to the root `Cargo.toml` at a pinned revision.
2. Reimplement `partition.rs` and `volume.rs` by calling it; keep `lib.rs`'s
   exports and `tests/first_slice.rs` unchanged. The tests are the contract.
3. Drop the direct `part-tables` and `fs-*` dependencies, then delete
   whatever is left of the port.

### Smaller thing worth fixing in rusty-backup anyway

The root package does not build on Windows with `--no-default-features`
(the `crate::update` uses described above). Not needed for this plan.
