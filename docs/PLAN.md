# Phase 1 implementation plan

Phase 1 of [BRIEF.md](BRIEF.md) (Index), split into eight milestones. Each one is usable on its own and lists the acceptance checks from the brief it must pass, plus the checks of its own that say it is done. Phases 2 and 3 are not planned here.

Status: milestone 3 is under way: every archive format in it is opened and listed, in a confined helper process, and tar, compressed files and LHA are hashed and listed from one read. **Milestone 1 is done** (2026-12-22); milestone 2 is under way: everything that can be built and tested on the Windows PC and WSL is; what is left needs a Mac or the NAS. The Windows desktop app, planned for milestone 7, was brought forward. Open items from it are in [OUTSTANDINGWORK.md](../OUTSTANDINGWORK.md).

| # | Milestone | Brief acceptance checks it closes |
| --- | --- | --- |
| 1 | Scanner, delta scans, CI on every target | Level 2 rescan; unreadable folder; nothing modified; CI builds all targets (binaries) |
| 2 | Controller layer; scan completeness: space, users, identity, load | Totals match `du` / Explorer; space report explains the gap |
| 3 | Archive handlers and level 3 | ZIP reported as fully extracted; one member listing for identical copies |
| 4 | Disk and optical images through rusty-backup | Same image as raw, CHD and zipped raw is one image |
| 5 | Hub, pairing, sync, and agent / hub roles | Agent scans with the hub down, then syncs; a repeated batch changes nothing |
| 6 | Analysis: duplicates and similarity | One changed file named; Equivalent on swap file / Desktop DB |
| 7 | Console and shells (read-only) and reports | (reports are visible; no brief check of its own) |
| 8 | Packaging and services | CI builds and tests all targets, with installers; nothing modified, end to end |

## Decisions that change the brief

Made 2026-12-22. [BRIEF.md](BRIEF.md) is left as written; where it and this section disagree, this section wins.

| # | Decision | The brief says | Where it lands |
| --- | --- | --- | --- |
| D1 | **Model / controller / shell, as in rusty-backup.** A controller layer sits between `nasdedup-core` and every front end: state, actions in, effects out, validation, no toolkit and no raw threads. The CLI, the web console and any desktop shell drive the same controllers. | A web console served by the hub; no layering named | Milestone 2 (the layer, with the CLI moved onto it), milestone 7 (the shells) |
| D2 | **Noise pairing instead of HTTPS**, modelled on MiSTerKVMS (`mkvm/src/secure.rs`, the `snow` crate, pure Rust). The hub has a permanent identity; each agent is issued its own key when it pairs; every connection gets fresh session keys. | "Transport is HTTPS"; enrolment with a console-issued token, then a per-agent credential | Milestone 5 |
| D3 | **Any node can be an agent, a hub, or both.** Every node runs the agent; a node may also run the hub. A second NAS is one more agent. There is still exactly one hub and one central index. | One hub on the DS920+; "the NAS" is the single reference set | Milestone 5 (roles), milestone 6 (reference volumes) |
| D4 | **Disk images are opened through the private `nasdedup-imageopen` crate** until rusty-backup has its own ([rusty-backup-dependency.md](rusty-backup-dependency.md)). | Link rusty-backup's crates; a small crate in rusty-backup if needed | Milestone 4 |

What each one must not lose from the brief:

- **D1** - the console stays read-only in phases 1 and 2, and login is still required.
- **D2** - nothing joins by being on the network: somebody signed in to the console approves each computer, and compares a number both ends work out from the encrypted handshake, so nobody can sit in between (2026-12-23; first a code from the console was to be typed in). The key never crosses the network in the clear. Phase 3 needs plans **signed** by the hub, and a Noise key encrypts but does not sign, so the hub also holds a signing key, shown to the agent at pairing.
- **D3** - "a verified copy on the NAS" becomes "a verified copy on a **reference volume**": a flag on a volume, set in the console. The phase 3 rule "a NAS plan may only remove a file when another verified copy stays on the NAS itself" becomes "on a reference volume of the same node". More than one hub, or hubs syncing with each other, is out of scope.

### Settled on 2026-12-22

| Topic | Decision | Lands in |
| --- | --- | --- |
| Licence | The applications (`nasdedup`, `nasdedup-hub`) are AGPL-3.0. Any crate split out for others to use is MIT. | Before the first push |
| Repository | GitHub; the owner creates it. CI first runs on the first push. | Before milestone 2 |
| External drives | The user says at setup which drives to index. A drive is **removable** unless the user marks it **permanent**; removable is the default. An absent removable volume is "not connected", and nothing on it is ended. | Milestone 2 |
| Synced folders | A folder inside a cloud sync root is labelled with its provider ("synced through OneDrive") where the provider can be identified, whether or not its files are placeholders. | Milestone 2 |
| Secure channel (D2) | The code is copied from MiSTerKVMS as a starting point and is free to diverge; no dependency on `mkvm`. | Milestone 5 |
| Hub signing key (D2) | Ed25519. The hub makes one at first start, or the user supplies their own (for a hub outside the Linux container, say). | Milestone 5 |
| Reference flag (D3) | On a volume, or on a folder within one (a share). A folder inherits its volume's flag unless it has its own. | Milestone 6 |
| Shells (D1) | A desktop shell **in addition to** the web console. The shared UI layer carries everything both need, as `../icon-emu` does with `icon-gui-core` and its web and native shells. | Milestone 7 |
| Console login | One password, chosen on the first visit; nothing is scanned before that (2026-12-23). It is reset from inside the container (`nasdedup-hub reset-password`), so access to the container is the recovery path. | Milestone 7 |
| Console transport | A browser cannot speak Noise, so the web console sits behind the user's reverse proxy, which holds the certificate. The hub serves the console as plain HTTP on a port of its own, meant for the proxy only; the bind address is a setting and defaults to localhost. | Milestone 7 |

### Settled on 2026-12-24

| Topic | Decision | Lands in |
| --- | --- | --- |
| Cleaning up | By **scripts the user runs**, in place of the brief's plans that agents carry out. There is no quarantine: the way back is the recycle bin, of the computer or of the NAS share. The script checks each file again, logs, and goes on after a failure. A signed plan and the hub's signing key are not needed for that. | Milestone 7 |
| What may go | A copy when an identical one stays, a version when the user chose another that stays, and junk. A file of the NAS only when what stays is on the NAS too. | Milestone 7 |
| Every computer sees everything | Each keeps a copy of the hub's combined index, unless the hub's user turns that off for it. | Milestone 7 |
| In the background | Per user, started at sign-in, with the app's own database and hub. Not a system service: that would have another user's rights, files and pairing. | Milestone 8 |
| Windows installer | Inno Setup for one user, as rusty-backup has it, in place of an MSI. | Milestone 8 |
| Damaged files | Every file is read again once a month, a share of them each night after the round, on the hub first. A damaged one is only reported, with where a good copy is; nothing repairs it. | Milestone 7 |
| Set aside | Recommendations to convert files (ISO to CHD, WAV to FLAC, H.264 to H.265). | Later |

Still open: the privilege model in [docs/security.md](security.md) has not been tried on the NAS.

## Build targets

Built and tested by `.github/workflows/release.yml` on every push.

| Platform | Target | Runner | Tested | Artifact today |
| --- | --- | --- | --- | --- |
| Windows x64 | `x86_64-pc-windows-msvc` | `windows-latest` | yes | zip (command line and app) |
| Windows x86 | `i686-pc-windows-msvc` | `windows-latest` | yes | zip |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `windows-11-arm` | yes | zip |
| macOS | `aarch64-apple-darwin` + `x86_64-apple-darwin` | `macos-26` | arm64 natively, x86_64 under Rosetta | universal binaries (`lipo`), the app in a dmg |
| Linux x64 | `x86_64-unknown-linux-gnu`, `-musl` | `ubuntu-24.04` | yes | tar.gz |
| Linux ARM64 | `aarch64-unknown-linux-gnu`, `-musl` | `ubuntu-24.04-arm` | yes | tar.gz |
| Linux app | x86_64 and aarch64, against the system's GTK 4 | `ubuntu-24.04`, `ubuntu-24.04-arm` | yes | deb, rpm |
| NAS hub | `linux/amd64` image | `ubuntu-24.04` | image runs `--version` and `migrate`, and `docker/compose.yml` on a made-up volume | `ghcr.io/danifunker/nasdedup-hub`, from main |

---

## Milestone 1 - scanner, delta scans, CI on every target (done)

Workspace skeleton, `nasdedup scan` at levels 0-2 into SQLite, working delta scans, and a CI matrix that builds every target.

**Brief acceptance checks**

- [x] A level 2 scan of a test tree, rescanned after edits, renames and deletes, hashes only the changed files, keeps hashes across renames, and marks deletions without deleting rows. *(`scan_delta::a_rescan_hashes_only_what_changed`, `cli_scan::scan_reports_a_delta_as_json_and_exits_zero`)*
- [x] A scan with an unreadable folder marks it incomplete and reports no deletions under it. *(`scan_delta::an_unreadable_folder_is_incomplete_and_nothing_under_it_is_deleted`, plus a real `chmod 000` test on Unix)*
- [x] Nothing on any scanned volume is modified, verified by comparing the test trees before and after. *(`scan_delta::scanning_and_verifying_leave_the_tree_untouched`; the full-volume form of this check is milestone 8)*
- [ ] CI builds and tests all targets in the Build section, including the three Windows targets and the macOS universal binary. *(The workflow is written and the three Windows targets build locally; it has not run on GitHub yet. Installers are milestone 8.)*

**Also done**

- [x] Levels 0 (rollup), 1 (metadata + sniffed type) and 2 (SHA-256 + CRC32); level 3 rules are accepted and scanned as 2.
- [x] Rules file (TOML): globs to levels, excludes, tags; versioned, and every scan records its rules version.
- [x] Renames and hard links keep their hash by file ID; hard links are counted once.
- [x] `scan --path` rescans one subtree; `scan --verify [--verify-sample N]` re-hashes to catch silent changes.
- [x] Symlinks, junctions and mount points are recorded and never followed; cloud placeholders are detected and never read.
- [x] `--format json` envelope and exit codes matching `rb-cli`; `show scans | errors | rules | version`.
- [x] Numbered SQL migrations applied at start-up; a newer schema is refused.

## Milestone 2 - controller layer; scan completeness: space, users, identity, load

The controller layer first, while the CLI is two verbs, then everything the Scanning section asks for beyond the walk itself.

**Brief acceptance checks**

- [ ] Totals match `du` (Linux, macOS) and Explorer (Windows) within hard-link and allocation differences, and the space report explains the gap on a volume with snapshots. *(Equal to `du` on Linux, with hard links, a sparse file and a rolled-up folder: `scan_delta::the_total_on_disk_is_what_du_says`. Open: macOS, and any volume with snapshots)*

**Milestone checks**

- [x] **Controller layer (D1):** a `nasdedup-controller` crate with one controller per task (scan, show). Actions in, effects out; slow work runs as a job with progress, cancel and a panic guard. No clap, no toolkit, no `println!`. *(`scan`, `show` and `volumes`; tests in `nasdedup-controller`)*
- [x] `scan` and `show` are rebuilt on their controllers; the verb modules only parse arguments and render effects. The CLI tests pass unchanged. *(The seven milestone 1 tests in `cli_scan`, untouched)*
- [ ] A boundary check in CI: shells do not import `nasdedup-core` directly, and controllers import no shell. *(`scripts/check-boundaries.sh` passes and was seen to fail on each kind of violation; the CI step is written but CI has not run)*
- [x] **The write ban** (docs/security.md, layer 2): clippy refuses any write, delete, rename or plain open in `nasdedup-core`, `nasdedup-handlers` and `nasdedup-controller`, so `platform::open_read` is the only way a scanned file is opened. *(Seen to refuse violations in each crate)*
- [ ] `space` table per volume and scan *(built, and run on a small FAT32 volume; vssadmin's figure needs an administrator, purgeable space on macOS is not asked for, and no volume with snapshots has been tried)*: capacity, used, free, sum of scanned bytes, and the platform extras (shadow copies, page and hibernation files, Recycle Bin; Time Machine local snapshots, APFS purgeable, Trash; Btrfs / LVM snapshots, Docker data; Synology snapshot list and `#recycle`).
- [x] Owners resolved: Unix UID to name, Windows owner SID to account; usage rolled up per account and per user profile. *(`show usage`; `scan_delta::usage_is_rolled_up_per_owner_and_per_home_folder`)*
- [ ] Volume identity on every platform: APFS volume UUID, Btrfs filesystem UUID inside the container, and a fallback that is stable across reboots. External drives recognised on any machine. *(Written for all three. Run on Windows (NTFS, FAT32, a network share) and Linux (ext4). Not run: macOS, Btrfs, and one drive moved between two machines.)*
- [x] Two shares of one volume, mounted separately, keep their own paths and do not end each other's rows. *(`cli_scan::two_mounted_parts_of_one_volume_do_not_end_each_other`, on Linux)*
- [x] Removable and permanent drives: removable by default, `mark` changes it, an absent one is "not connected" or "missing" and nothing on it is ended, even when it is pulled mid-scan. *(`volumes`, `scan_delta::a_volume_that_goes_away_mid_scan_ends_nothing`)*
- [x] Folders inside a cloud sync root are labelled with the provider. *(`scan_delta::folders_in_a_sync_root_carry_the_provider`)*
- [ ] Sync providers recognised on a real synced folder. *(Never met one: see OUTSTANDINGWORK.md 1c)*
- [x] Expansion flags on level 0 folders (2% of capacity, top 20, growth since the last completed scan). *(`show flags`; thresholds in the rules file)*
- [x] Ctrl-C ends a scan cleanly as `interrupted` (exit 130) and the next scan resumes. *(`cli_scan::ctrl_c_ends_a_scan_as_interrupted_and_the_next_one_resumes`, run on Windows and Linux)*
- [ ] Low CPU and I/O priority. *(Built for all three and applied to the scan's own threads; `--full-speed` turns it off. Accepted by Windows; read back from the kernel on Linux; not run on macOS, and its effect on the NAS is unmeasured)*
- [ ] Cloud placeholders verified on real iCloud and OneDrive folders: a scan triggers no download.
- [x] `tags` table filled from the rules; tagged paths marked on their entries. *(`scan_delta::entries_carry_the_tags_of_the_rules_in_force`)*
- [x] `scan --path` on a folder that has been deleted ends its rows when the parent is readable. *(`scan_delta::rescanning_a_deleted_folder_ends_what_was_in_it`)*
- [ ] **Measure the first NAS share**: MB/s hashed on the DS920+, rows and database bytes per file. Replace the planning estimates in the brief's Index size table and size the scan schedule from it.

## Milestone 3 - archive handlers and level 3

The handler registry, the `IndexCtx` implementation, and the archive formats.

**Brief acceptance checks**

- [x] A ZIP whose members exist extracted elsewhere is reported as fully extracted, without unpacking the ZIP to disk. *(Size and stored CRC32 first, then a full hash of the extracted file. The report itself is milestone 6; this milestone must store what it needs, and does: `contents::zip_members_match_their_extracted_files_without_being_unpacked`.)* *(Done with the report, `nasdedup show extracted`)*
- [x] Ten identical copies store one member listing. *(For archives: `contents::ten_copies_store_one_listing_and_the_tree_is_untouched`. For disk images in milestone 4.)*

**Milestone checks**

- [x] Handlers: ZIP, 7z, tar with gz / bz2 / xz / zst, and single compressed files. *(Listings of 4 real ZIPs and 200 real tarballs, over 14,000 files, equal Python's own readers)*
- [x] Handlers: LHA, CAB, and RAR in both formats. *(RAR is listed by a reader of our own and unpacked by the `rars` crate, both in Rust. Every file it unpacked from 21 archives made with WinRAR, of all methods and solid ones, had UnRAR's hash. On 38 RAR, 7 LHA and 18 CAB files from real use, names, sizes and CRC32 equal 7-Zip's wherever 7-Zip could read the file, but for the accented names in two LHA files that do not say which code page they use: we spell those letters `%xx`, 7-Zip guesses, wrongly)*
- [x] `containers` table; member entries keyed by the container's content hash, not by path. *(Migration 4; members have a table of their own, since they belong to content and `entries` to paths)*
- [x] Recursion (a ZIP inside a tar) with a chain of parents; each container records handler ID and version, and bumping a version re-indexes only that handler's containers. *(`contents::archives_inside_archives_are_listed_with_their_parents`, `a_new_handler_version_reindexes_only_its_own`)*
- [x] Limits: nesting depth 8, expanded bytes per container and per scan, compression-ratio cap, members per container, scratch budget; all in the rules file. An archive bomb test. *(`contents::a_bomb_is_stopped_and_noted`, `each_other_limit_stops_what_it_should`; the per-scan limit has no test of its own)*
- [x] A handler error, or a crash inside one, is a note on the container; the scan completes. *(`contents::damaged_archives_are_listed_as_far_as_they_go`, `a_handler_that_panics_is_a_note`)*
- [x] External handler protocol (one JSON object per line), with 7-Zip as the fallback; the platform works fully without it. *(`[[external]]` in the rules file; nothing outside is run unless it is named there. `contents::an_outside_program_lists_what_the_user_gave_it`, `seven_zip_lists_a_format_nothing_here_reads`)*
- [x] Containers are re-indexed only when their hash changes.
- [x] The unprivileged helper process of docs/security.md, layer 3. *(`core/src/helper.rs`, `platform/confine/`. `isolation::a_confined_process_cannot_break_out` tries to read, create, run, connect and take memory, on Windows and on Linux, there also as root with and without capabilities; `a_crash_a_hang_and_greed_cost_one_file_each`, `limits_reach_into_the_helper`, `a_cancel_ends_a_helper_at_once`, `without_a_helper_archives_stay_closed`. 370 real archives give the same 31,327 members as without it, in about the same time. On macOS it runs in CI, and the scanner watches the memory. Outside programs are not confined yet)*

## Milestone 4 - disk and optical images through rusty-backup

**Brief acceptance checks**

- [x] The same disk image as raw, CHD and zipped raw is recognised as one image. *(A CHD is an archive with the image as its one member, so all forms lead to one content hash and one listing: `images::a_mac_disk_is_the_same_raw_as_a_chd_and_zipped`, `a_disc_is_the_same_as_an_iso_a_bin_and_a_chd`; also real CHDs made by chdman. A partition gets a hash of its own only when nothing can read it)*
- [ ] Ten identical copies store one member listing.

**Milestone checks**

- [x] The rusty-backup decision is made: the routing is ported into the private `nasdedup-imageopen` crate, to be replaced by rusty-backup's own crate later ([rusty-backup-dependency.md](rusty-backup-dependency.md)). First slice done: raw images, MBR / GPT / bare volumes, FAT / exFAT / NTFS, unparsed for the rest.
- [x] `nasdedup-imageopen` completed: container formats (VHD, VHDX, VMDK, VDI, QCOW2, DMG, compressed raw, CHD), the partition schemes of PCs, Macs, the Amiga, SGI and Sun, and all of rusty-backup's filesystem drivers that a hard disk or DMG has. *(One disk in every virtual form lists the same contents as its raw image, and a real DMG its 242 files; `tests/images.rs`. Gaps are in OUTSTANDINGWORK.md)*
- [ ] The pinned revision builds on all three Windows targets in CI. *(Builds locally on all three.)*
- [ ] `rb-disk` handler: container, partition map, each partition, each filesystem, each file with data fork, resource fork, type and creator codes. *(Built for MBR, GPT, Apple's map and bare volumes, with FAT, exFAT, NTFS, HFS, HFS+, MFS and ext; in every build. Type and creator codes are read and not stored yet)*
- [ ] Boot blocks and partition-map area hashed separately.
- [x] A partition no filesystem crate can parse is stored as `unparsed` with its raw hash, and is never called a duplicate on file contents. *(A member of the kind `partition`)*
- [x] Optical images (ISO, BIN/CUE, CHD): every filesystem on a hybrid disc. *(ISO 9660 with Rock Ridge and Joliet, UDF 1.02 to 2.50, the Mac side of a hybrid disc, raw BIN, CHD, and a Dreamcast's GD-ROM; `images::a_dreamcast_disc_is_read_as_one_and_by_track`)*
- [x] Classic Mac archives through `arc-mac` (StuffIt, BinHex, MacBinary, Compact Pro). *(`tests/mac.rs`; 17 real ones from the Info-Mac collection list completely)*

## Milestone 5 - hub, pairing, sync, and agent / hub roles

**Brief acceptance checks**

- [x] Agent keeps scanning with the hub down, then syncs; a repeated sync batch changes nothing. *(`sync::what_changed_is_sent_and_sending_again_changes_nothing`)*

**Milestone checks**

- [x] `nasdedup-hub serve --agents`: takes agents on threads of its own (no axum: a handful of computers). Each computer's index is a database of its own, so a fault in one touches no other; `hub.db` brings them and the hub's own together for the reports and can be made again from them (the user's decision, 2026-12-23). *(`hub/src/{agents,store}.rs`, `core/src/sync/`; `the_combined_index_is_made_from_the_others_and_can_be_made_again`, `a_damaged_index_is_made_again_and_a_cleared_one_is_gone`)*
- [x] Sync batches are numbered per agent, zstd-compressed JSON inside the secure channel, and confirmed one by one; a schema mismatch is refused. *(Changed from the brief: a folder's present state is sent and not its history, so there is no scan ID in the key and sending twice is harmless. The hub makes its own history from what differs)*
- [x] **Pairing (D2):** the user names the hub in the app; the hub holds the connection until somebody who is signed in to its web pages lets the computer in, with the same six digits shown at both ends (the user's decision, 2026-12-23, in place of the brief's token). The agent remembers the hub's identity and is issued its own key, stored with owner-only permissions and never printed. Clearing a computer deletes its key and everything it sent. *(`nasdedup-link`; `hub/tests/computers.rs`; by hand with the Windows app)*
- [x] Later connections prove the agent's key; a connection without a known key gets nothing but the pairing exchange. An agent can be revoked on the hub, and paired again. *(`a_wrong_key_or_hub_gets_nowhere`, `a_computer_is_let_in_sends_its_index_and_is_cleared_out_again`)*
- [ ] The hub's signing key exists and its public half is given to the agent at pairing (used from phase 3).
- [x] No connection carries index data in the clear; a test captures a sync and finds no path or hash in it. *(`a_paired_agent_talks_to_its_hub_and_nobody_can_listen`)*
- [ ] **Roles (D3):** every node runs the agent; `nasdedup-hub` is optional on any node. An agent is configured with one hub address, and works with none.
- [x] Hub and agent run together on one development machine against localhost, with no container. *(`hub/tests/computers.rs`, and by hand on Windows with NASTest)*
- [x] Copies are found between any two machines, also when the hub has none: it asks both for samples of files of one size. *(`copies_on_two_machines_are_found`, `copies_on_two_computers_are_found_when_the_hub_has_none`)*
- [ ] A real PC syncs with the hub on the NAS; then a Mac, and a Linux PC.
- [ ] A second NAS joins as an agent only, from the same image with the hub switched off.
- [ ] The agent on a hub node scans its shares mounted read-only, excluding the hub's data folder.
- [x] The hub scans the machine it runs on, as an option: `nasdedup-hub serve --shares DIR` scans every folder in it, listed anew each time and without those given to `--exclude`, compares and writes a report every day; one round at a time, however long it takes; missed and cut-off rounds are made up for. It uses the agent's code and a database of its own, which the hub takes in like any other machine's once it can. Other computers use `nasdedup service`. *(`controller/src/service.rs`, `hub/tests/serve.rs`. The command in `docker/compose.yml` ran on Ubuntu 24.04 with a read-only system, read-only shares, no network and two capabilities. Not run in Docker or on the NAS)*
- [ ] `docker/compose.yml` runs in Container Manager on the DS920+.

## Milestone 6 - analysis: duplicates and similarity

**Brief acceptance checks**

- [ ] A copy with one changed file is reported as such, with the file named.
- [ ] Two copies that differ only in a swap file or Desktop DB are classed as Equivalent.
- [x] A ZIP whose members exist extracted elsewhere is reported as fully extracted. *(`nasdedup show extracted`: `contents::an_archive_whose_files_all_lie_on_disk_is_reported_as_unpacked`, for every archive format)*

**Milestone checks**

- [x] **Exact duplicates in one index**, brought forward: files and whole folder trees, one copy kept per volume, copies on other volumes counted apart, hard links and tagged copies left out, a low and high figure with the method. *(`nasdedup show duplicates` and two pages in the app; `core/tests/duplicates.rs`, one test per rule. On 426 real files the extra bytes equal an independent count; 2 million files take about 6 seconds)*
- [x] **Reference volumes (D3):** a mark on a volume or a folder, set by the user; "on the NAS" in every report below means "in the reference set". *(Migration 5; `nasdedup mark --as reference`, `show reference`, a button and a page in the app. `core/tests/reference.rs`)*
- [x] **Copies without reading everything:** `scan --quick` reads names, sizes and dates; `compare` takes three 64 KiB samples of files that share their size with another, `compare --confirm` reads those in full. Likely copies are never in the certain figures. The app has all three steps, and asks before a full scan of a network share. *(Tried read-only on two real shares of the NAS over the network: 3,730 files in 5 s, 41,000 files in 150 s, and 18 s to compare all files over 50 MiB in 1.5 TB)*
- [ ] Per file on a computer: verified copy on the NAS, copy only on another computer, duplicated within this machine, or the only copy anywhere; reclaimable bytes per machine, volume, user and folder.
- [x] NAS duplicates within and across the shares; whole duplicated folder trees reported as one item. *(Shares of one server with the same capacity count as one disk, and a file reached through two shares as one file: `duplicates::shares_of_one_server_are_one_disk`, `a_share_inside_another_share_makes_no_duplicates`)*
- [ ] Similarity classes (Identical, Equivalent, Superset or superseded, Similar, Unrelated) from file coverage per partition, with the volatile-file rules.
- [x] **Siblings among archives and disks** (asked for on 2026-12-23): what holds mostly the same files as another, or as the folder it was unpacked to, with what differs, never counted as copies. ZIP, 7z, RAR, ISO, BIN, CHD and disk images. *(`siblings` tests: `an_archive_is_like_the_folder_it_was_unpacked_to_and_built_in`, `archives_and_disks_with_few_differences_are_like_each_other_in_any_form`; the module header of `siblings/mod.rs` says how. Dates back a match up and never make one)*
- [x] **Siblings among songs** (asked for on 2026-12-23): one recording in several files, whatever their format, bitrate, encoder or tags, the best first; and for each music folder how many of its songs are elsewhere as good, only worse, or not at all. Whole songs are compared piece by piece, so that a cut, a remix or a live version is told apart; where that is not certain the user is asked. *(`core/src/songs.rs`, `songs/compare.rs`, `handlers/src/media_music.rs`; `a_song_is_known_in_every_format_and_with_other_tags`, `songs_of_two_computers_are_compared_on_the_hub`, `what_the_user_says_about_two_songs_counts`. Measured on 628 pairs of versions of 30 real songs: no other version was taken for the same)*
- [x] **Sorting out a folder** (same day): every song, video and picture in chosen folders against other chosen ones. *(`core/src/sorting.rs`; the pages Media folders and Sort out folders, and `show songs`, `show videos` or `show photos` with `--sort-out --against`; `every_file_of_a_messy_folder_is_looked_for_in_the_tidy_ones`)*
- [x] **Similar documents** (same day): drafts and other versions of a text in PDF, Word, Excel, PowerPoint, OpenDocument, e-books, RTF, HTML and plain text. For keeping order, never counted as copies. *(`core/src/documents.rs`, `handlers/src/document.rs`; `a_document_is_known_in_every_format`)*
- [x] **Potential cleanup** (same day): build output, caches, temporary files, large logs, crash dumps, old installers and versions, by name and place. Only listed. *(`core/src/junk.rs`; `build_output_and_old_logs_are_listed_for_cleaning_up`)*
- [x] A CHD and the GDI folder of the same Dreamcast game. *(Listed as an unpacked archive; `images::a_dreamcast_chd_is_its_gdi_packed`)*
- [x] **Siblings among pictures** (asked for on 2026-12-23): one picture in several files, by a very small copy of each and when it was taken; two moments are never one picture. Edited ones, series and doubtful ones are listed apart. *(`core/src/photos.rs`, `photos/small.rs`, `handlers/src/media_photo.rs`; `versions_series_and_edits_are_told_apart`, `a_picture_is_known_in_every_format_and_the_next_shot_is_another`. Measured on 10 photos with 60 made versions and 1737 film scenes: of 700,000 pairs of strangers two had more than 0.95 of the detail in common, versions 0.97. 60,000 pictures compared in 17 s)*
- [x] **Siblings among videos** (asked for on 2026-12-23): one film or episode in several files, by the rhythm of the bytes its pictures take, so nothing is decoded; with the languages of each, since a copy in another language is no extra copy. Longer or shorter ones and doubtful ones are listed apart. *(`core/src/videos.rs`, `videos/rhythm.rs`, `handlers/src/media_video.rs`; `versions_of_an_episode_are_found_and_its_languages_count`, `a_film_is_known_in_another_size_codec_and_language`. Measured on 76 files, 2850 pairs: versions score 16 or more, others 11 at most)*
- [x] **A disc and what was extracted from it** (asked for on 2026-12-23): every title of a DVD or Blu-ray image is a video of its own, found in the read that hashes the disc's files. *(`handlers/src/media_disc.rs`, `media_stream.rs`; `an_extracted_film_is_found_on_its_disc`, `a_dvds_files_in_a_folder_are_one_film`, `an_encrypted_disc_says_so`)*
- [x] Siblings among folders, worked out once after each scan and kept (`results`). *(`siblings::two_folders_with_few_differences_are_like_each_other`, `folders_that_are_the_same_are_no_siblings_and_the_result_is_kept`)*
- [ ] Siblings for TAR, LHA and CAB.
- [ ] Bottom-k sketches of member sets for candidate search; families with a suggested best copy.
- [ ] Downloads, intentional duplicates, large files and growth, rebuildable data.
- [ ] Every figure carries a low and high estimate and its method.

## Milestone 7 - console and shells (read-only) and reports

- [x] **The simple face** (the user's decision, 2026-12-23): a short setup on the hub's pages (password, shared folders and time, computers) and in the app (NAS or not, approval, folders), then one screen that sorts files by where their other copies are: on the hub, twice on this computer, on another computer, nowhere else. The detailed pages are behind **Advanced**, unchanged. *(`core/src/whereabouts.rs`, `controller/src/app/home.rs`; `each_file_of_a_computer_is_in_one_group_by_where_its_copies_are`, `the_setup_leads_to_a_home_screen_that_says_where_the_copies_are`, `a_scan_is_started_and_planned_from_the_pages`; by hand with the Windows app)*
- [x] **Reviewing and cleaning up** (the user's decisions, 2026-12-23): the files of a group one by one, with a bar of types, filters, every copy of a file, and "keep both" for what is wanted twice. Picked files go on named cleanup lists. A list becomes a PowerShell script **the user runs**: it checks size and SHA-256 again and that the copy that stays is there, and moves files to the Recycle Bin. The program itself still removes nothing before phase 3. *(`core/src/{whereabouts,cleanup}.rs`, `controller/src/{files,script}.rs`, `controller/src/app/review.rs`; `a_cleanup_list_names_a_copy_that_stays_for_every_file_that_goes`, `the_script_checks_each_file_again_before_it_goes`; by hand with the Windows app)*
- [x] **Opened overnight:** what the nightly rounds read in full is opened in the same read (archives, disk images, songs, videos, pictures), and files read before that nobody opened follow, so that a quick scan and some nights come to what a full scan finds. *(`compare::compare_and_open`; `some_nights_of_reading_come_to_what_a_full_scan_finds`, `a_round_opens_archives_while_it_reads_in_full`)*
- [x] **Certain comparisons on request:** a full check from the app or the hub's pages, reading in full overnight (likely copies first, then everything), and "Compare fully" for chosen files, where each side reads its own copy. *(`compare::read_in_full`, `controller/src/control.rs`, `hub/src/store.rs`; `a_scan_is_started_and_planned_from_the_pages`)*
- [x] The web console: a shell over the milestone 2 controllers, served by the hub, login required, read-only. *(`nasdedup-hub serve --web`, which also starts and plans the hub's own scans; `tests/web.rs`, and `docker/hub/try-compose.sh` in CI. A first version: the desktop app's pages, over one machine's index)*
- [x] Native desktop apps, one per system, over one shared `AppController` (`nasdedup-controller::app`). They hold no logic, so what one can do they all can.
  - [x] Windows (`nasdedup-win32`, `nasdedup-app.exe`): Win32 with the system's controls, light and dark, per-monitor scaling. *(Run and driven on Windows 11 at 100% scaling)*
  - [x] macOS (`nasdedup-appkit`): AppKit, with a sidebar and the system's symbols. *(`scripts/mac-app-tour.sh` goes through it on GitHub's Macs, macOS 15 and 26, light and dark; not yet on one of the user's)*
  - [x] Linux (`nasdedup-gtk`): GTK 4 and libadwaita. *(Gone through on Ubuntu 26.04 with `scripts/linux-app-tour.sh`, light, dark and in a small window; not yet with a real hub, on Wayland or at a high resolution)*
- [x] **Cleanup lists take versions and junk, and scripts run anywhere** (asked for on 2026-12-24): PowerShell, and bash for Linux, a Mac, a Synology, Git Bash and WSL, with each folder as it is called where the script runs. The hub's pages have ticks, lists and the script too. *(`sync::a_cleanup_list_takes_versions_and_junk_and_never_more_than_was_meant`, `a_file_of_the_hub_goes_only_when_a_copy_stays_there`; `controller/src/script.rs` runs the scripts on real files; `hub/tests/web.rs`)*
- [x] **Looking before deciding** (same day): files beside each other, pictures shown and sound and video played on the hub's pages, previews and the user's own player in the Windows app. *(`controller::app::beside`, `hub/src/web/media.rs`, `win32/src/look.rs`)*
- [x] **Search, and what is on one disk only** (same day). *(`sync::a_search_finds_every_copy_and_the_report_names_what_is_on_one_disk_only`)*
- [x] **All computers in the app** (same day): the hub's index is copied to each computer in blocks, as soon as it changes. *(`share::only_what_changed_travels_and_the_copy_is_the_same`, `hub/tests/computers.rs`)*
- [x] **Files the disk damaged are found and reported** (same day), by reading a share of them again every night. *(`core/tests/recheck.rs`, `service::a_round_finds_a_damaged_file_and_says_so`)*
- [x] **Extra copies as folders, files or types** (asked for on 2026-12-26), on the hub's pages and in the apps: pairs of folders with a hint which side looks organized, a choice for each view which folder's copies stay, filters, and named lists of what is left out. What is on one disk only is no longer on the hub's first page. *(`controller/src/found.rs`, `core/src/views.rs`, `hub/src/web/review.rs`; `folders_that_mirror_each_other_are_one_pair`, `the_side_with_folders_looks_organized_and_either_can_stay`, `one_copy_stays_whichever_is_chosen`, `patterns_leave_out_names_endings_and_folders`, `hub/tests/web.rs`)*
- [x] **A log that outlives the container, and rounds that go on where they were** (asked for on 2026-12-26). The hub keeps a week of logs beside its index, says when a run was cut off and what was last heard of it, and how much memory it has; how much is logged is chosen on the Settings page. A round that is cut off goes on after the folders it had scanned, and a step the program does not survive is left out until the next day. *(`hub/src/logbook.rs`, `core/src/steps.rs`; `a_week_of_logs_is_kept_and_old_days_are_packed`, `a_run_that_was_cut_off_is_told_of`, `a_round_that_was_cut_off_goes_on_where_it_was`, `a_step_that_is_cut_off_again_and_again_is_left_out_for_a_day`)*
- [ ] Every milestone 6 report browsable; CSV and JSON export.
- [ ] Scan status per agent, with every unreadable path listed.

## Milestone 8 - packaging and services

**Brief acceptance checks**

- [x] CI builds and tests all targets in the Build section, including the three Windows targets and the macOS universal binary. *(With installers.)*
- [ ] Nothing on any scanned volume is modified, verified by comparing checksums of the test trees before and after. *(End to end: installed agent, scheduled scan, sync.)*

**Milestone checks**

- [ ] macOS `.dmg` (in place of a `.pkg`, the user's decision, 2026-12-25), with `NasDedup.app`, signed and notarized; Full Disk Access instructions on first run. *(`installer/macos-dmg.sh`. The launchd plist is written by `nasdedup background on`. The app asks for Full Disk Access before a check that needs it and opens that page of System Settings, and leaves other apps' data out without it, 2026-12-26. Not yet tried on a Mac that refuses)*
- [x] Linux `.deb` (`cargo-deb`) and `.rpm` (`cargo-generate-rpm`) with a systemd unit, for `x86_64` and `aarch64`. *(Installed and tried by CI on 2026-12-24. The unit is the user's own and written by `nasdedup background on`)*
- [x] Windows installer and a zip; checks go on in the background. *(Inno Setup and a program of the user's, see "Settled on 2026-12-24"; installed and tried by CI, not yet on a user's computer)*
- [x] A release job, from main and marked as a prerelease; unsigned builds install and run; signing is optional, and there for the Mac.

---

## Risks found in milestone 1

See the milestone 1 report in [OUTSTANDINGWORK.md](../OUTSTANDINGWORK.md) § Risks. The two that shape later milestones:

1. **rusty-backup as a library** - the format crates are clean pure-Rust libraries; the dispatch that ties them together is not in any of them. Decided: port it into the private `nasdedup-imageopen` crate and keep it in step by hand until rusty-backup has its own.
2. **Volume identity in the container and on macOS** - written in milestone 2, not yet run on either.
