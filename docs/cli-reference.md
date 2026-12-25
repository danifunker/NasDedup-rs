# nasdedup CLI reference

Generated from the clap definitions by
`cargo run -p nasdedup-agent --example generate_cli_docs`. Do not edit by hand.

Exit codes: 0 success, 1 failure, 2 usage error, 3 not found, 4 permission denied,
6 scan completed but some paths could not be read, 130 interrupted.
`--format json` wraps every result as
`{ "schema_version": 1, "status": { "error", "code", "message" }, "result": ... }`.

## Global flags

| Argument | Description |
| --- | --- |
| `--format <FORMAT>` | Output format for the verb's result |
| `--db <FILE>` | The agent's database. Defaults to the per-user data folder (`nasdedup/agent.db`), or `NASDEDUP_DB` when set |
| `--log-level <LEVEL>` | Log verbosity on stderr |

## `nasdedup scan`

Scan a folder into the agent's database. A repeat scan is a delta: only new and changed files are read, renames keep their hash, and missing files are marked deleted (rows are never removed). Reads only; nothing under PATH is modified

| Argument | Description |
| --- | --- |
| `--path <DIR>` | The folder to scan. Symlinks, junctions and mount points below it are recorded but never followed Required. |
| `--rules <FILE>` | Rules file (TOML): path globs mapped to scan levels, excludes and tags. Defaults to the built-in rules; print those with `nasdedup show rules` |
| `--level <N>` | Scan everything at one level (0 rollup, 1 metadata, 2 hash, 3 contents), ignoring the rules' levels and excludes. For tests and one-off checks |
| `--verify` | Re-hash files the delta scan would trust, to catch content that changed without a metadata change. Add `--verify-sample` to check only a share |
| `--verify-sample <PERCENT>` | With `--verify`: the percentage of unchanged hashed files to re-read |
| `--quick` | Read names, sizes and dates only, and nothing inside any file. The way to begin with a large network share: follow it with `nasdedup compare`, which reads a little of the files that have the size of another one |
| `--threads <N>` | Hashing threads. Default: the CPU count, at most 4 |
| `--full-speed` | Compete with other programs for the CPU and the disk. By default a scan gives way to them, which also makes it slower on an idle machine |
| `--volume-id <ID>` | Use this volume ID instead of the detected one. Needed where the mount's device cannot be seen, as inside the hub's container |

## `nasdedup compare`

Find copies without reading everything: files that have the same size as another are compared by three small samples, and with --confirm in full. Works on what was scanned before, also at level 1. Reads only

| Argument | Description |
| --- | --- |
| `--confirm` | Then read likely copies in full, to be certain of them. That can take long: run it without this first, and it says how much there is to read |
| `--everything` | And then all other files, so that whatever comes later can be compared for certain at once |
| `--min-size <MIB>` | Leave files smaller than this many MiB alone. Folders that hold such files are then not compared as a whole |
| `--threads <N>` | Reading threads. Default: the CPU count, at most 4. More can help with a network share |
| `--full-speed` | Compete with other programs for the CPU and the disk |

## `nasdedup recheck`

Read files again whose contents are known, to find those that were damaged on the disk: changed though nobody wrote to them, or unreadable. Reports only

| Argument | Description |
| --- | --- |
| `--days <DAYS>` | Read only the share of one day, when all files are to come by in this many. Those not read for the longest come first. Without it all are read now |
| `--threads <N>` | Reading threads. Default: the CPU count, at most 4 |
| `--full-speed` | Compete with other programs for the CPU and the disk |

## `nasdedup mark`

Say whether a volume is always connected (permanent) or comes and goes (removable, the default), and which volumes or folders are the reference set, where the copies that count are kept. Changes the agent's database only

| Argument | Description |
| --- | --- |
| `--volume <ID|DIR>` | The volume: its ID as `show volumes` prints it, or any folder on it. It need not have been scanned yet |
| `--folder <DIR>` | Only this folder and what is in it. For `reference` and `not-reference` |
| `--as <KIND>` | `permanent` for a drive that is always connected, `removable` for one that comes and goes. Every volume is removable until marked. `reference` for one that holds the copies that count, such as a NAS Required. |

## `nasdedup service`

Scan on a schedule and write a report: the one command a NAS container or a background service runs. Reads only

| Argument | Description |
| --- | --- |
| `--path <DIR>` | A folder to scan. Give it once for each Required. |
| `--at <HH:MM>` | When to start, every day, by this machine's clock. The first round starts at once, and so does one that was missed or cut off. A round runs until it is finished; times that pass meanwhile are skipped |
| `--quick` | Scan names, sizes and dates only. What --confirm and --everything read later is also opened: archives, disk images, songs, videos and pictures |
| `--compare` | After the scans, look for likely copies, as `nasdedup compare` does |
| `--confirm` | And read likely copies in full, to be certain of them |
| `--everything` | And then all other files, over as many rounds as it takes, so that whatever comes later can be compared for certain at once |
| `--until <HH:MM>` | Read no further file in full after this time; the next round goes on. Files being read are finished, and a scan is never stopped |
| `--min-size <MIB>` | Leave files smaller than this many MiB out of the comparison |
| `--recheck <DAYS>` | Read files again at night, so that all come by once in this many days, and report those that were damaged on the disk. 0 for never. The hub with its web pages does it in 30 days unless told otherwise, all else only when told |
| `--report <DIR>` | Write report.html and duplicates.csv into this folder after each round. It cannot be inside a folder that is scanned |
| `--rules <FILE>` | Rules file, as for `scan` |
| `--exclude <NAME|PATH>` | Leave this folder or file out, besides what the rules leave out. Give it once for each. A name or part of a path (cache, homes/*/tmp) is left out wherever it is, a full path only there. `*` and `?` stand for any characters of one name. What was recorded of it leaves the reports; no file is touched |
| `--full-speed` | Compete with other programs for the CPU and the disk |
| `--once` | Do one round now and end |

## `nasdedup background`

Check chosen folders every day without a window, from when you sign in. It uses the same folders, database and hub as the app, and needs no administrator. Reads only

### `nasdedup background on`

Start it now and whenever you sign in

| Argument | Description |
| --- | --- |
| `--path <DIR>` | A folder to check, in place of those chosen before. Give it once for each |
| `--at <HH:MM>` | When to check, every day. One that was missed is made up for |

### `nasdedup background off`

End it, and do not start it any more

### `nasdedup background status`

Say whether it is on, and what it checks

### `nasdedup background run`

Be that program. This is what the system starts; it ends when it is turned off

## `nasdedup hub`

Join the hub on your NAS, and send it this computer's index, so that copies on two computers are found

### `nasdedup hub pair`

Join a hub, such as the one on your NAS. It holds the line while you let this computer in on its web pages; the address to open is shown here, and a number that has to be the same there. From then on `hub sync` sends this computer's index to it, and `service` does so after every round

| Argument | Description |
| --- | --- |
| `<ADDRESS>` | The hub's name or address, such as nas.local, with :PORT if it is not 8425 Required. |

### `nasdedup hub sync`

Send the hub what changed since the last time: names, sizes, dates, owners and checksums, never what is in a file. Then read small samples of the files the hub has some of the same size of, so that copies on two computers are found. Network drives are left out; the computer they are on sends its own

| Argument | Description |
| --- | --- |
| `--no-compare` | Read no samples |

### `nasdedup hub status`

Say which hub this computer has

### `nasdedup hub leave`

Forget the hub. What it has of this computer stays there until it is removed there too

## `nasdedup show`

Read the agent's database: past scans, the paths a scan could not read, the volumes it knows, and the scan rules in force

### `nasdedup show scans`

List the scans in the database, newest first

| Argument | Description |
| --- | --- |
| `--limit <N>` | Show at most this many |

### `nasdedup show errors`

List every path one scan could not read, and its verify mismatches

| Argument | Description |
| --- | --- |
| `<SCAN>` | The scan ID, as printed by `scan` and `show scans` Required. |

### `nasdedup show volumes`

List every volume the database knows, whether it is permanent or removable, and whether it is connected now

### `nasdedup show space`

Show where each volume's space went: what the system says is used, what the scan saw, and what is known about the difference

| Argument | Description |
| --- | --- |
| `--scan <SCAN>` | One scan's figures instead of each volume's latest whole-volume scan |

### `nasdedup show usage`

Show how much each account owns and each home folder holds. Hard links are counted once

### `nasdedup show flags`

List the rolled-up folders that may be worth scanning in full: large, among the largest, or grown since the last scan

### `nasdedup show duplicates`

List the files and whole folders that are there more than once, those that would free most first. One copy is kept on every volume in these figures; copies on other volumes, which may be backups, are counted apart. Copies are certain when both were read in full, and likely when `nasdedup compare` found their size and samples the same. Files the rules exclude are not in the index, so look into a folder before removing it

| Argument | Description |
| --- | --- |
| `--limit <N>` | Show at most this many. The totals are always of all |
| `--reference` | Only copies in the reference set, such as those on a NAS. See `mark --as reference` |

### `nasdedup show reference`

Show what the reference set has already, for every volume outside it: which files and whole folders are there, and how much is not. Mark the reference set with `mark --as reference`

| Argument | Description |
| --- | --- |
| `--missing` | List what the reference set does not have, instead of what it has |
| `--limit <N>` | Show at most this many. The figures are always of all |

### `nasdedup show extracted`

List the archives whose files all lie on disk as well, unpacked

### `nasdedup show siblings`

List the archives, disk images and folders that hold mostly the same files as another one, and what differs. An archive is also compared with the folder it was unpacked to. These are not copies and are in no other figure. Compared are folders, ZIP, 7z and RAR, discs (ISO, BIN, CHD) and disk images. Worked out after each scan

| Argument | Description |
| --- | --- |
| `--limit <N>` | Show at most this many, up to 1000 |

### `nasdedup show songs`

List the songs that are there in several files, whatever their format, quality or tags: files with the same sound, and those that sound the same. With --folders, say for each music folder how many of its songs are elsewhere too, as good or not. Only music that was read in full counts

| Argument | Description |
| --- | --- |
| `--folders` | Compare each music folder with everything outside it |
| `--versions` | List shorter cuts, remixes and doubtful pairs instead, which are not counted as the same song |
| `--sort-out <DIR>` | Go through all songs in this folder: is each one elsewhere, and as good? May be given more than once |
| `--against <DIR>` | With --sort-out: look only in this folder. May be given more than once |
| `--limit <N>` | Show at most this many |

### `nasdedup show videos`

List the films and episodes that are there in several files, by what they show and not by their names, with the languages of each. Read are MP4, MOV, MKV, WebM and MPEG files, and the films on DVD and Blu-ray images. Only what was read in full counts

| Argument | Description |
| --- | --- |
| `--folders` | Compare each folder with videos with everything outside it |
| `--versions` | List longer, shorter and doubtful ones instead, which are not counted as the same |
| `--sort-out <DIR>` | Go through all videos in this folder: is each one elsewhere, and as good? May be given more than once |
| `--against <DIR>` | With --sort-out: look only in this folder. May be given more than once |
| `--limit <N>` | Show at most this many |

### `nasdedup show photos`

List the pictures that are there in several files: smaller, saved again, in another format or sent by a messenger. Read are JPEG, HEIC, PNG and WebP. Only pictures that were read in full count

| Argument | Description |
| --- | --- |
| `--folders` | Compare each folder with pictures with everything outside it |
| `--versions` | List edited, doubtful and next shots instead, which are not counted as the same |
| `--sort-out <DIR>` | Go through all pictures in this folder: is each one elsewhere, and as good? May be given more than once |
| `--against <DIR>` | With --sort-out: look only in this folder. May be given more than once |
| `--limit <N>` | Show at most this many |

### `nasdedup show documents`

List documents with much the same text, whatever their format, the newest of each group first. They are not copies and are in no other figure

| Argument | Description |
| --- | --- |
| `--limit <N>` | Show at most this many groups |

### `nasdedup show junk`

List what may be tidied up, by name: build output, caches, temporary files, large logs, old installers and the like. Nothing is removed

| Argument | Description |
| --- | --- |
| `--limit <N>` | Show at most this many |

### `nasdedup show search`

Find every copy of something by words of its name or folder, whatever the other copies are called. A SHA-256 finds that content

| Argument | Description |
| --- | --- |
| `<WORDS>` | Words that all have to be there, in any order and case Required. |
| `--inside` | Look inside archives and disk images too |
| `--limit <N>` | Show at most this many files |

### `nasdedup show damaged`

List the files that were damaged on the disk, as `recheck` and the hub's nightly rounds found them, and where a good copy is

### `nasdedup show only`

Sum up by folder which files are on one disk only, and so not backed up. Folders of junk are left out

| Argument | Description |
| --- | --- |
| `--limit <N>` | Show at most this many folders |

### `nasdedup show computers`

On a hub: list the computers that send their index here, and when they last did

### `nasdedup show whereabouts`

Sum up where else the files of each computer are: on the hub, twice on one drive, on another computer, or nowhere. With --format json also the largest folders of each group

### `nasdedup show contents`

List what is inside an archive, inner archives included. Without FILE, list every archive that has been opened, those listed only in part first

| Argument | Description |
| --- | --- |
| `<FILE>` | The archive, where it is now. It must have been scanned at level 3 |

### `nasdedup show rules`

Print the built-in rules as TOML, to save and edit for `scan --rules`

### `nasdedup show version`

Print the version, the database schema version and the handlers built in

