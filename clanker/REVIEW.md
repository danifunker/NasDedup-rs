# Review of the whole code base

2026-12-22, on commit `a58ab2a`. Every crate, `docker/`, `scripts/`, the CI workflow and the pre-commit hook were read. Line numbers are those of that commit, before the fixes. `core` is `crates/nasdedup-core/src`, `controller` is `crates/nasdedup-controller/src`, `handlers` is `crates/nasdedup-handlers/src`.

**Confirmed** means reproduced by a test that failed, or proven by following the code. **Suspected** means neither.

Nothing was found that writes to or deletes a scanned file by itself. Two ways to get there by configuration were: 9 and 10.

## Fixed, most severe first

Those marked (test) have a test that failed before the fix.

### Wrong or lost results

1. **A folder replaced by a file stayed in the index.** `core/scan.rs:1539`, `1545`, `1569`. Only the folder's own row was ended; everything in it stayed live for good and turned up as copies. Confirmed (test).
2. **A file could get another file's hash on FAT and exFAT.** `core/scan.rs:1327`. These file systems keep no file IDs: Windows reports the place of the folder entry, Linux makes numbers up at each mount. A new file with the ID, size and date of an earlier one took over its hash unread. Files of a ROM set have equal sizes and dates, and SD cards are exFAT. On Linux it also made `compare` call every file changed after the card was mounted again (`core/compare.rs:263`). Confirmed from the code and the systems' documentation (test with a stand-in for the file system).
3. **Archives passed for unpacked when part of them was nowhere else** (`show extracted`). Confirmed (tests):
   - ZIP members with the same name: only the last was known. `handlers/archive_zip.rs:41`
   - The same in a cabinet: the second got the hash of the first. `handlers/archive_cab.rs:58`
   - A member whose size is not stated was stored as empty and then ignored. `core/duplicates.rs:791`
4. **A rollup ended rows it had no right to.** `core/scan.rs:884`. A level 0 folder that could not be listed, or whose drive had been pulled, ended everything recorded in it and was stored as empty and complete. Breaks a hard rule. Confirmed (test).
5. **Archives cut short passed for complete.** Confirmed (tests): RAR 4 (`handlers/archive_rar.rs:91`), a single compressed file (`handlers/archive_tar.rs:154`), LHA (`handlers/archive_lha.rs`). In a plain tar half a file also got a hash (`core/contents.rs:503`).
6. **An archive the scan's own limit cut short was never opened again**, though the limit says nothing about it. `core/opener.rs:271`. Confirmed (test).
7. **The report left out half of each estimate.** `controller/report.rs:85`. It showed the high figure as "certain" without the low one or the method; on Btrfs, the target, the low one is 0. Breaks a hard rule. Confirmed (test).
8. **One share was explained as the whole volume.** `core/scan.rs:377`. The space report took everything on the other shares for unexplained. Confirmed (test).

### The service and the hub

9. **The report could be written into a scanned folder** when its folder was named by a relative path. `controller/service.rs:455`. Breaks a hard rule. Confirmed (test).
10. **The same through a second mount**: with the `docker` share scanned too, `/data` is also `/shares/docker/...`, so the report went into a scanned share and the live database was indexed. `controller/service.rs:209`, `controller/scan.rs:217`. Confirmed from the code (path logic tested; not tried in Docker).
11. **`--until` that had passed meant "until tomorrow".** `controller/service.rs:387`. After a long night, or at the first start, whole files were read all day. Confirmed (test).
12. **With `--until` the largest files were never confirmed.** `core/compare.rs:278`. They were dropped half read each morning and begun again each night. Files being read are now finished. Up to 256 of them were also stored only together; now a few at a time. Confirmed (test).
13. **A full disk ended the service**, which Docker then started again, round after round. `controller/service.rs:261`. Confirmed (test).
14. **Trouble went unsaid.** The scan's notes, such as "archives were not opened", were dropped (`controller/service.rs:348`), and a failed comparison left yesterday's report standing (`:369`). Confirmed.
15. **A second round in the night the clocks go back.** `controller/service.rs:441`. Confirmed (test).
16. Smaller, confirmed: `--once` stopped by Ctrl-C ended with code 0, now 130 (test); log lines came late and with the time of printing (test); files not reached were reported twice with `--confirm`; `--format json` was ignored by `service`, `serve` and `migrate` (test); the hub's `--version` was not the build's (test); a missing `--shares` folder had code 1, now 3 (test); `mark` with a wrong name left an empty database; the CSV said it held everything and did not say what it left out.

### Archive readers

17. **7z decompressed everything whatever the limits said.** `handlers/archive_7z.rs:47`. Only the block with an inner archive is read now, up to it, and what is skipped counts. Confirmed (test).
18. **One bad header ended a ZIP's listing.** `handlers/archive_zip.rs:44`. Confirmed (test).
19. **gzip and bzip2 files padded with zeros could not be read.** `handlers/codec.rs:76`. Confirmed (test).
20. **Sparse files of GNU tar had a made-up name and a false hash.** `handlers/archive_tar.rs:52`. Confirmed (test).
21. **A tar that begins with an unnamed header was not recognised.** `handlers/archive_tar.rs:44`. Confirmed (test).
22. **Outside programs stood in our current folder**, which may be a scanned one, and on Unix what they started outlived them. `core/platform/program.rs:34`. Confirmed (tests).
23. Smaller, confirmed: a RAR 5 size near 2^64 made the reader go round; the checksum 0 of WinZip's encryption was taken for a real one.

### Platforms, the app, other

24. **The Windows app used freed memory** when its window was closed under an open dialog. `crates/nasdedup-win32/src/window.rs:420`. Confirmed from the code, not reproduced, so untested.
25. **The app could keep old tables after a scan** that ended while the last figures were still loading. `controller/app.rs:857`. Confirmed (test). And a selected row could be another one with the same path (`:664`).
26. **Two programs opening a new database at once: one failed.** `core/db.rs:47`, `88`. Confirmed (test).
27. **Unix**: a link put in a file's place between the look and the read was followed (`core/platform/unix.rs:68`, `83`; test). Every Mac was called "unknown" (`core/platform/mod.rs:253`; test). Dates past 2262 wrapped or crashed a debug build (`unix.rs:44`; test). On macOS volumes past 16 TiB would wrap (`unix.rs:218`) and `/Volumes/Macintosh HD`, a link, counted as a part of the system volume (`:394`); both from the code.
   On macOS a folder's volume was worked out by device number, which put files of the Data volume under the System volume; found by the first test run on a Mac (`unix.rs:348`; test).
   The System and Data volumes also share one device number, by which a scan notices that it leaves its volume: a scan of `/` would have listed all of Data as part of System (`core/platform/unix.rs:49`; test).
   **A greedy archive had no memory limit on a Mac**, where the system accepts the limit and ignores it (`core/platform/confine/unix.rs:185`; test). The scanner watches it there now.
28. **The list of volumes named whichever part was mounted first**, in Docker perhaps `/etc/hosts`. `core/volumes.rs:165`. Confirmed (test).
29. A rename that only changes case was counted as a hard link and a deletion (test); a folder kept the date and owner of its first scan (test). `core/scan.rs:1582`, `1105`.
30. `nasdedup-imageopen`, not used by a scan yet: partition offsets could overflow or lie outside the image, entries were numbered wrongly (test), and a damaged folder that leads back to itself was walked almost without end (`src/partition.rs:93`, `src/volume.rs:165`).

### CI and tests

31. **Windows**: two tests failed on all three targets. `crates/nasdedup-core/tests/scan_delta.rs:27` used the temp folder by its short name (`C:\Users\RUNNER~1`), so the folders the test wanted to fail did not match. The program itself resolves its paths first.
32. **The real archive handlers were never tested in the confined helper.** `crates/nasdedup-handlers/tests/isolation.rs` used stand-ins. One archive of every format now goes through it on every target.

## Still open

Not fixed, because the damage is small, the fix is large, or it cannot be tried here.

| What | Where | Standing |
| --- | --- | --- |
| Btrfs numbers files per subvolume. Fixed for shares of one volume (`files_of_two_shares_with_the_same_id_are_two_files`). Still open over the network, where two shares have volume IDs of their own: copies with the same number and date in both count as one file | `core/duplicates.rs`, `one_per_file` | Suspected |
| The reference report does not notice that a file outside the set and its "copy" inside it are one file, reached through two shares | `core/reference.rs:355` | Confirmed from the code |
| If two files hold the same inner archive and the scan is cut off in the wrong moment, the inner one may never be listed. The same when only the inner format's handler gets a new version | `core/contents.rs:398` | Suspected; the second confirmed from the code |
| A hostile cabinet can keep a helper busy for hours. It can do nothing else. There is no limit on the time for one file | `handlers/archive_cab.rs:53` | Confirmed from the code |
| A cabinet of a set with a file that crosses into another lists nothing | `handlers/archive_cab.rs:32` | Confirmed from the code |
| A tar cut exactly between two members is complete, as is one written without an end mark | `handlers/archive_tar.rs:52` | Confirmed from the code |
| A `\` in a file name inside a tar from Unix becomes a `/` | `handlers/lib.rs:69` | Confirmed from the code |
| The limit of 2000 to 1 is right for deflate; blank images in xz, bzip2 or Zstandard pass it and are cut short with a note | `core/rules.rs:121` | Confirmed from the code |
| Windows: a link put in a file's place between the look and the read is followed, as it was on Unix | `core/platform/windows.rs:251` | Confirmed from the code |
| Windows: what an outside program started itself is not ended with it | `core/platform/program.rs:34` | Confirmed from the code |
| Windows: a program started by us at the same instant as a helper may inherit the helper's pipe | `core/platform/confine/windows.rs:260` | Suspected |
| A name that is valid Unicode and spelled like our escape for an invalid one is taken for it | `core/platform/names.rs:54` | Confirmed from the code; needs intent |
| `nasdedup show ... \| head` ends with a panic and code 101 when the reader closes the pipe | `crates/nasdedup-agent/src/cli/verbs/` | Confirmed from the code |
| "Scan again" in the app joins the mount point and the stored path, which is wrong for a volume mounted in part. Such mounts do not exist on Windows | `controller/app.rs:412` | Confirmed from the code |
| Tests that prove little: `app::a_scan_fills_every_page` expects "0 or more" rows of four pages; the bind mount test in `cli_scan` and the 7-Zip test pass where they cannot run | | Confirmed |

## Suggestions, not defects

- Raise a handler's version for the archives that hold its format as well.
- An exit code of its own for a database that is busy (now 2, "usage error").
- Escape control characters of file names in the terminal and the log.
- Start a round when the list of shares changes, not only at night.
- One message instead of eight when the app cannot read its database.
- Recognise `.zst` files that begin with a skippable frame, as some parallel compressors are said to write.
- List all members of a ZIP that share a name, which needs a reader of the central directory of our own.
- Build the handlers with fewer features in CI: `gzip` without `tar` opens no `.gz`, though the version report lists it.
