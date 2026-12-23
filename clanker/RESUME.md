# Resume prompt

Written 2026-12-22, part-way through milestone 3. Paste everything below the line into a new session opened in this repository.

---

You are picking up NasDedup-rs, a cross-platform Rust system that indexes every file on a home network (two Macs, a Windows PC, a Linux PC, a Synology DS920+), including the contents of archives and disk images, to find exact and near-duplicate files and recommend space savings. Milestone 1 is built and milestone 3 is under way. Your job is to continue it.

## Read first, in this order

1. `CLAUDE.md` - the hard rules. They are binding.
2. `docs/PLAN.md` - the milestones, the "Decisions that change the brief" table (D1 to D4), and the "Settled on 2026-12-22" table. Where the plan and `docs/BRIEF.md` disagree, the plan's decisions win.
3. `docs/security.md` - the privilege model and the four-layer read-only design.
4. `OUTSTANDINGWORK.md` - what is open, unverified or risky.
5. `docs/rusty-backup-dependency.md` - only when touching `nasdedup-imageopen`.

## State of the repository

- Seven crates under `crates/`: `nasdedup-core`, `nasdedup-controller`, `nasdedup-win32` (the native Windows app), `nasdedup-handlers`, `nasdedup-imageopen`, `nasdedup-agent` (the `nasdedup` binary), `nasdedup-hub` (a skeleton).
- `nasdedup scan` works at levels 0 to 3 into SQLite with delta scans, `--verify`, `show scans | errors | volumes | space | usage | flags | contents | rules | version`, and `mark` (permanent or removable volumes). The CLI drives controllers and never names `nasdedup-core`.
- 175 tests pass on `x86_64-pc-windows-msvc` and `i686-pc-windows-msvc`. Clippy with warnings denied, fmt and the CLI docs check are clean. Default, `rb-disk` and `rar` builds succeed on all three Windows MSVC targets.
- **Nothing has ever been committed.** Milestone 1 is staged on `main` with no commits; the milestone 2 work is unstaged on top of it. There is no remote; the owner will create the GitHub repository. Do not commit or push unless asked.
- **CI has never run.** The core, controller and handler tests (172) have passed on Linux under WSL; nothing has run on macOS, on Btrfs or on the NAS. Expect fixes on the first push.
- Development machine: Windows 11, PowerShell, with Git Bash available.

## What to do

Milestone 2 is done as far as this PC can take it; the open boxes in `docs/PLAN.md` need a Mac, the NAS, a real synced folder or a volume with snapshots. The Windows app (from milestone 7) is built. Next:

1. The duplicate and reference reports are done for one index (`duplicates.rs`, `reference.rs`, `compare.rs`). The way to look at a NAS over the network: `scan --quick`, `mark --as reference`, `compare`, then `show duplicates --reference` and `show reference`. Next: the hub (milestone 5), so that each machine scans itself, or similarity. Milestone 3 leaves only what OUTSTANDINGWORK.md lists.
2. The macOS (AppKit) and Linux (GTK 4) apps over `nasdedup_controller::app`, each on a machine that can run it.
3. Watch the disk: C: on the development PC has little room. Build with `CARGO_INCREMENTAL=0`, and not every target at once.

Tick each acceptance check in `docs/PLAN.md` as it passes and remove the matching item from `OUTSTANDINGWORK.md`.

## Rules that are easy to break

- Phases 1 and 2 never modify a scanned file. Nothing deletes anything until phase 3.
- Never follow a symlink, junction or mount point; never read a cloud-only placeholder. Do not point a scan at a OneDrive or iCloud folder until placeholder detection has been tested on a real one. This PC has OneDrive at `~/OneDrive` and no iCloud folder.
- Rows are ended, never deleted. Schema changes are new numbered migrations.
- Do not modify `../rusty-backup`, `../MiSTerKVMS` or `../icon-emu`. rusty-backup types stay inside `nasdedup-imageopen`.
- Never write "the NAS" into code or schema: say reference volume.
- Comments in `.rs` files are one line, two at most. ASCII only in CLI text and logs.
- Every new behaviour gets a test that names the acceptance check it covers.
- Session documents written for or by an AI assistant (like this one) go in `clanker/`, not the repo root or `docs/`.

## Decisions already made (do not reopen)

- Licence: the applications are AGPL-3.0; a crate split out for others is MIT. No LICENSE file exists yet. `nasdedup-imageopen` is ported from AGPL code and stays AGPL unless its owner relicenses it.
- Agent to hub: Noise pairing, code copied from MiSTerKVMS as a starting point and free to diverge. Hub signing key is Ed25519, hub-made or user-supplied.
- Web console: behind the owner's reverse proxy; the hub serves plain HTTP on its own port, localhost by default. Local accounts; password reset from inside the container.
- A desktop shell in addition to the web console.
- Reference flag: on a volume, or on a folder within one.
- The NAS agent runs as root in the container with shares mounted read-only and capabilities dropped. Handlers run in an unprivileged helper that is handed open read-only handles (milestone 3). A file that is hashed and indexed is read once, not twice.

## Still open

- Phase 3 as a review script the user runs, instead of the agent deleting anything itself. Under consideration.
- The NAS privilege setup is designed, not tried. The helper's confinement is tested on Windows and x86_64 Linux; on macOS, musl, ARM Linux and in a container it has never run.
- Index size ran about 330 bytes per row against the brief's 250; measure on the first NAS share.

## When you report

Say what works, what does not, and what is unverified, with the test output behind each claim.
