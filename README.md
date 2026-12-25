# NasDedup-rs

A cross-platform Rust tool that indexes files across a home network (computers and a Synology NAS), including the contents of archives and disk images, to find exact and near-duplicate files and recommend space savings.

- Requirements: [docs/BRIEF.md](docs/BRIEF.md)
- Plan and status: [docs/PLAN.md](docs/PLAN.md) - milestone 1 of 8 is done, milestone 2 is under way
- Open work and risks: [OUTSTANDINGWORK.md](OUTSTANDINGWORK.md)
- CLI reference: [docs/cli-reference.md](docs/cli-reference.md)

**Nothing here modifies or deletes a scanned file.** What you do not need goes on a cleanup list, and a list becomes a script that you read and run yourself.

## What works today

`nasdedup scan` walks a folder and records it in a local SQLite database:

| Level | Records |
| --- | --- |
| 0: Rollup | Total bytes and file count per folder |
| 1: Metadata | Path, size, times, file ID, owner, detected type |
| 2: Hash | Level 1 plus SHA-256 and CRC32 of the whole file |
| 3: Contents | Level 2 plus what is inside archives, discs and disk images, what a song sounds like, what a video or picture shows, and the text of a document |

A repeat scan is a delta: only new and changed files are read, renames and hard links keep their hash, and files that are gone are marked deleted without removing their rows. A folder that cannot be read is marked incomplete and nothing under it is marked deleted.

```
nasdedup scan --path D:\Media
nasdedup scan --path D:\Media --format json
nasdedup scan --path D:\Media\Films --verify          # re-hash to catch silent changes
nasdedup show scans
nasdedup show errors 3
nasdedup show songs --sort-out D:\Misc --against D:\Music  # is my misc music there already, as good?
nasdedup show videos                                  # one film in several files, with languages
nasdedup show photos                                  # one picture in several files
nasdedup show documents                               # drafts and other versions of a text
nasdedup show junk                                    # build output, caches, large logs
nasdedup show search holiday 2019                     # every copy, whatever the others are called
nasdedup show only                                    # what is on one disk only, so not backed up
nasdedup recheck                                      # read all again, to find files the disk damaged
nasdedup background on --path D:\Photos               # check every day, also when nothing is open
nasdedup show rules > rules.toml                      # edit, then: scan --rules rules.toml
```

The database defaults to the per-user data folder; set `--db` or `NASDEDUP_DB` to put it elsewhere.

## Building

```
cargo build --workspace --release
cargo test --workspace
```

Needs Rust stable and a C compiler (for the bundled SQLite, liblzma and libzstd). See [CONTRIBUTING.md](CONTRIBUTING.md).

## Layout

| Crate | What it is |
| --- | --- |
| `crates/nasdedup-core` | Schema, rules, scanner, delta scans, hashing, the handler trait |
| `crates/nasdedup-controller` | What the user is doing: one controller per task, shared by every front end |
| `crates/nasdedup-handlers` | Content handlers, each behind a cargo feature |
| `crates/nasdedup-imageopen` | Opens disk images, partitions and filesystems; a private stand-in for a future rusty-backup crate |
| `crates/nasdedup-agent` | The `nasdedup` CLI and (later) service |
| `crates/nasdedup-win32` | The native Windows app, `nasdedup-app.exe` |
| `crates/nasdedup-appkit` | The native Mac app, `NasDedup.app` |
| `crates/nasdedup-gtk` | The native Linux app, `nasdedup-app` (GTK 4) |
| `crates/nasdedup-hub` | `nasdedup-hub`, the program for the NAS: scans the NAS itself on a schedule; receiving other computers is not built yet |

## License

[GNU AGPL v3.0](LICENSE).
