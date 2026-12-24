# Contributing to NasDedup-rs

The conventions here follow [rusty-backup](../rusty-backup)'s, cut down to what this project needs. [CLAUDE.md](CLAUDE.md) is the overview; [docs/BRIEF.md](docs/BRIEF.md) is the requirements; [docs/PLAN.md](docs/PLAN.md) is the order of work.

## Development setup

### Prerequisites

- Rust stable (the workspace `rust-version` is 1.89).
- A C compiler for the bundled SQLite, liblzma and libzstd: MSVC Build Tools on Windows, Xcode command-line tools on macOS, `build-essential` on Linux.
- Network access on the first build: cargo fetches the pinned rusty-backup revision from GitHub.

### First-time setup

```bash
cargo test --workspace     # also installs the pre-commit hook (cargo-husky)
```

To build against `../rusty-backup` instead of the pinned revision, see [docs/rusty-backup-dependency.md](docs/rusty-backup-dependency.md).

### Build / run / test

See CLAUDE.md § Build Commands.

### A made-up NAS to build against

```bash
python scripts/sample-nas.py           # two rounds as docker/compose.yml runs them, a few seconds
python scripts/sample-nas.py --full    # the same, reading everything and opening archives
```

It makes a small volume under `sample-nas/` (not in git) with known contents: a film twice, a folder twice, an unpacked archive, a hard link, two files of one size that differ, and copies in places that are left out. It runs the hub on it, changes some files, runs it again, and checks what the hub found each time and that it changed nothing. Work on something new here first, and add the case it needs to `make()`; a real NAS takes a day to answer. The container itself is tried by `docker/hub/try-compose.sh`, in CI. Synology's kernel has no seccomp; `scripts/without-seccomp.py` runs a program on Linux as if there were none.

Those files hold random bytes. For anything that reads formats (photos, music, video, documents, disc and disk images), use real ones: `scripts/nas-test-set.py` downloads and puts together about 1 GB of free files under `NASTest/` (not in git), with a `README.txt` of what is a copy of what. The downloads, their checksums and licences are in `scripts/nas-test-set.tsv`. `docker/compose.test.yml` scans that folder on a NAS.

## Hard rules

These are binding. A change that breaks one is wrong even if every test passes.

### Read-only until phase 3

- Phases 1 and 2 never modify a scanned file. Open with `platform::open_read`, never `File::create`, `OpenOptions::write`, `fs::rename`, `fs::remove_*`, `fs::copy` onto a scanned path, or anything that sets times or permissions.
- A lint enforces this: `clippy.toml` lists the banned calls, and `nasdedup-core`, `nasdedup-handlers` and `nasdedup-controller` deny them outside tests. An exception is an `#[allow(clippy::disallowed_methods)]` on one statement or function with a comment saying what it touches. Never put one on a module or a crate.
- The only things the agent writes are its own database and, from milestone 3, a scratch folder outside every scan root.
- Tests may build and change trees; code under `crates/*/src` may not. A test that scans must compare the tree before and after when it adds a new way of reading (see `scan_delta::scanning_and_verifying_leave_the_tree_untouched`).
- Never follow a symlink, junction or mount point. Never read a cloud placeholder: check `FileMeta::placeholder` before any open.

### Rows are ended, never deleted

- `entries` only grows. A file that is gone, changed, moved, excluded or rolled up gets `deleted_in_scan` and an `end_reason`.
- A folder whose listing failed or broke part-way is `incomplete`, and nothing under it is ended. "Could not read" is never "deleted".
- Nothing in `store.rs` may issue `DELETE FROM entries`.

### Pure Rust first

- Prefer a pure-Rust crate. A C or C++ dependency goes behind a cargo feature in `nasdedup-handlers` and must build on `x86_64-`, `i686-` and `aarch64-pc-windows-msvc`, both macOS architectures, and Linux gnu and musl before it joins `default`.
- FFmpeg and 7-Zip are external programs, run through the external-handler protocol. Do not add `ffmpeg-next`, `compress-tools`, or anything that links libarchive.
- The platform must work fully, minus those features, when no external handler is installed.

### Streaming

- Read in 64 KiB - 1 MiB blocks. Never hold a whole file, archive or image in RAM.
- Handlers stream; spill to scratch only when a format needs seeking, inside the budget.

### rusty-backup

- Link its crates; never run `rb-cli`.
- Only `nasdedup-imageopen` may name a rusty-backup type, and none may appear in its public API. That crate is a stopgap to be replaced by rusty-backup's own; keeping the seam clean is what makes the swap cheap.
- Never edit `../rusty-backup` from here. If it lacks something, stop and write the smallest change needed in `docs/rusty-backup-dependency.md`.

## Patterns to follow

### One platform layer

All `cfg(windows)` / `cfg(unix)` code is in `crates/nasdedup-core/src/platform/`. The scanner sees `FileMeta` and `VolumeInfo` and has no `cfg` of its own. How a volume gets an ID that is the same on every machine is in `platform/identity.rs`; stored paths come from `VolumeInfo::relative`, never from the mount point alone. A new OS-specific fact is a new field there, filled on every platform (or `None` with a line in OUTSTANDINGWORK.md).

### SQL in one place, and portable

Every statement the scanner runs is in `store.rs`. Use INTEGER, TEXT and BLOB, `ON CONFLICT`, and plain comparisons; no SQLite-only functions, so Postgres can replace it later. Schema changes are new numbered files in `migrations/`; a shipped migration is never edited.

### Controllers

Shell -> controller -> core, down only; `scripts/check-boundaries.sh` enforces it (CI runs it).

- One controller per task in `nasdedup-controller`: `apply(Action)` and `tick()` return effects. `Action` and effect enums are exhaustive, and a shell matches them with no `_` arm.
- Slow work, anything touching a disk or the database, is a `job::Job`, which gives progress, cancel and a panic guard. Nothing else starts a thread.
- A failure is a `Failure` with a kind; the shell decides what that looks like. Core marks an error a caller must tell apart with `error::not_found` or `error::refused`.
- Plain data a shell needs is re-exported by the controller crate. A shell never names `nasdedup-core`.

### Verbs

One module per verb under `crates/nasdedup-agent/src/cli/verbs/`: parse clap `Args` into an action, run the controller with `drive::run`, render the effect. It returns `Result<i32>`, the exit code; `exit::from_failure` codes a controller's failure so the code survives `.context(..)`.

### Handlers

Implement `nasdedup_core::handler::Handler`. `sniff` decides by content; the name only ever yields `Confidence::Maybe`. `index` writes to an `IndexCtx`, checks `within_budget`, and turns its own failures into `emit_note`. Bump `version()` to make the next scan re-index what the handler covers.

## Specific rules

### Logging

- Use the `log` crate in library and CLI code. Log lines go to stderr; results go to stdout, so `--format json` stays parseable.
- `eprintln!` only in `main` for the final error line, and inside `#[cfg(test)]`.

### Comments

- **One line. Two if it truly needs it. Never three or more.** Inline `//` and doc `///` alike.
- If it does not fit, it is documentation: put it in the module's `//!` header or a `docs/` page and point at it.
- Say **why**, not what.

### Error handling

- `anyhow::Result` and `?` for propagation. An error a script should distinguish carries a code (`cli/exit.rs`).
- A per-path failure during a scan is not an error return: it is a `scan_errors` row, a count, and exit code 6.

### Output

- Plain ASCII in CLI text and log messages. No Unicode glyphs.
- JSON fields are added freely; removing or renaming one bumps `output::SCHEMA_VERSION`.

### Tests

- Every behaviour from the brief gets a test whose comment or name says which acceptance check it covers.
- Scanner tests live in `crates/nasdedup-core/tests/`; CLI tests drive the real binary from `crates/nasdedup-agent/tests/`.
- Tests must pass on Windows, macOS and Linux. Use the `fail_dirs` hook for a folder that cannot be listed (portable), and a real permission test behind `#[cfg(unix)]`.
- On NTFS, stat a path to read its times; a directory listing is updated lazily.

## Commit & PR guidelines

- Write commit messages that explain the **why**; the diff shows what changed.
- One logical change per commit. The pre-commit hook runs `cargo fmt`, so do not bundle formatting noise.
- Before opening a PR: `cargo build --workspace --all-targets` (zero warnings), `cargo test --workspace` (green), `cargo clippy --workspace --all-targets -- -D warnings`.
- Tick the acceptance check in `docs/PLAN.md` in the same commit that makes it pass, and remove the item from `OUTSTANDINGWORK.md`.
