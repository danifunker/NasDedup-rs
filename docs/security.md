# Security model

Proposed 2026-12-22. Nothing here is built yet except the read-only scanner and the write ban (layer 2 below); each section names the milestone that builds it. The Synology parts are from documentation and general Docker behaviour and have **not been tried on the DS920+**.

## What needs protecting

1. **The scanned files.** Phases 1 and 2 never change them; phase 3 changes them only on the machine that holds them, from a plan the user approved.
2. **The index.** It holds every file name, size, hash and owner on the network. It is as sensitive as a directory listing of everything.
3. **The scanner itself.** It runs with wide read access and parses archives and disk images it did not create. That is the largest attack surface in the system.

## Reading everything: privilege per platform

The scanner needs to read every file and needs nothing else. Each platform has a way to grant exactly that.

| Platform | Runs as | How it reads everything | How writes are prevented |
| --- | --- | --- | --- |
| NAS (Docker) | root in the container | `CAP_DAC_READ_SEARCH`, and `CAP_DAC_OVERRIDE` to write to `/data` whoever owns that folder; all others dropped | Shares are bind-mounted `:ro`; root filesystem read-only; only `/data` is writable |
| Linux | a systemd service | `AmbientCapabilities=CAP_DAC_READ_SEARCH`, no full root | `ProtectSystem=strict`, `ReadWritePaths=` the database folder only |
| Windows | a service as LocalSystem | `SeBackupPrivilege` with `FILE_FLAG_BACKUP_SEMANTICS` (already how files are opened) | Handles are opened for read only; no write access is ever requested |
| macOS | a launchd daemon as root | root, **plus Full Disk Access granted by the user** | Files opened `O_RDONLY` |

Notes:

- **NAS.** Root in the container with the shares mounted read-only can read every file regardless of owner, mode or Synology ACL, and cannot write to them even if the code tried. The container needs no network privilege, no `--privileged`, and no Docker socket. Things root still cannot read: an encrypted shared folder that is not unlocked, and anything not mounted into the container. `#recycle`, `#snapshot` and `@eaDir` are excluded by rule.
- **NAS, as built** (`docker/compose.yml`). `CAP_DAC_OVERRIDE` gives nothing on the shares: a read-only mount refuses everyone, and remounting takes `CAP_SYS_ADMIN`. Tried under the same restrictions on a PC (`touch`, `rm` and a remount all fail as root), not in Docker and not on a NAS. It has no network at all until the hub has something to receive.
- **macOS.** Root is not enough. Mail, Messages, Photos, Desktop, Documents and other apps' containers are behind TCC, and only a user can grant Full Disk Access, in System Settings. Without it those folders are recorded as unreadable, and the scan report says so.
- **Not running privileged** is always allowed. The agent then indexes what its account can read and lists the rest under `show errors`. This is today's behaviour.
- `O_NOATIME` needs ownership or `CAP_FOWNER`. On a read-only mount access times are not updated anyway, so the NAS container does not need it.

## Read-only by construction (milestones 2 to 4)

The aim: no write can reach a scanned file by accident, and a handler can read a file it has no permission on without holding any privilege itself. Four layers, each of which holds if the one above it fails.

**1. Handlers never see a path.** A handler is given an open reader (`IndexCtx`), not a file name, so it has nothing to open, rename or delete. This is already how the `Handler` trait is written.

**2. One place opens files, and it opens them read-only.** `platform::open_read` is the only function that opens anything under a scan root. A CI check enforces it: clippy's `disallowed-methods` bans `File::create`, `OpenOptions::write`, `fs::write`, `fs::remove_file`, `fs::rename` and the rest in `nasdedup-core` and `nasdedup-handlers`, with the database code as named exceptions (scratch code joins them in milestone 3). Built in milestone 2: the list is in `clippy.toml`, `nasdedup-controller` is under it too, and plain opens (`File::open`, `fs::read`) are banned with the writes. Two limits: a lint sees Rust calls, not what a C library does, and `unsafe` code, which could make the system calls itself, is allowed only in `platform/`.

**3. The parsing runs in a helper process that holds no privilege.** The privileged parent walks the tree and opens each file read-only, then hands the **open handle** to the helper. An open read-only handle carries its access with it, so the helper reads the file even though its own account could not open it, and it cannot turn that handle into a writable one. The helper has no access to the scan roots at all; the handles it is given are the only way in.

| Platform | Handle passed by | Helper confined by |
| --- | --- | --- |
| Linux, NAS | `SCM_RIGHTS` over a socket | a seccomp filter with a short list of allowed calls, none of which opens, creates, runs or connects anything; `no_new_privs`, no capabilities, an unprivileged UID when the agent is root and may change it; a memory limit |
| Windows | `DuplicateHandle` with read access only | a token that grants nothing: no privileges, low integrity, restricted to the null SID, which also keeps it off the network; a job that allows no second process and limits memory |
| macOS | `SCM_RIGHTS` over a socket | the `pure-computation` sandbox profile; the scanner watches its memory |

Built in milestone 3 (`helper.rs`, `platform/confine/`) and tested by a helper that tries to get out, on Windows, Linux and macOS in CI. macOS does not enforce a memory limit, so there the scanner looks every 50 ms how much the helper holds and ends one with too much.

**A kernel without seccomp.** On the DS920+ the helper ended at once (2026-12-23), as it does where the kernel has no seccomp filters; Synology is known to leave them out. There, and only there, other things take the filter's place, and the helper must get **all** of them or it reads nothing: an empty root folder that only root can write to (`/var/empty`, by `chroot`), the account `nobody`, no capabilities, `no_new_privs` and no new processes. It then has no file to open and nothing to run. What is not taken away is the network: a parser that was taken over could reach it, with nothing but the archive it was reading. The container that scans had no network for that reason, until it was merged with the console (the user's decision, 2026-12-23). This needs `SETUID`, `SETGID`, `SYS_CHROOT` and `KILL` in the container; the helper gives them all up. `scripts/without-seccomp.py` imitates such a kernel, and CI runs the same breakout test under it.

- The helper is the same program started again with one argument, so there is nothing extra to install.
- A file that is hashed and only read forward by its handler is read once: the scanner hashes it and passes the bytes on through a pipe. The hash is never the helper's word, since phase 3 decides by it.
- It is trusted with nothing. What it says about an archive is checked for form and size, and it can store a listing only for content it asked about first. A fooled parser can still lie about the archive it was reading.
- One that crashes, hangs or runs out of memory is ended, and that file gets a note.
- If no helper can be started, it cannot be confined, or it could not be ended, archives stay closed and the scan says why. They are never read unconfined instead.

**4. The operating system refuses writes, whatever the code does.**

| Platform | How |
| --- | --- |
| NAS (Docker) | Shares bind-mounted `:ro`, capabilities dropped so root cannot remount. Even root's writes fail in the kernel. |
| Linux | `ProtectSystem=strict` with no scan root in `ReadWritePaths`: systemd gives the service a read-only view of the whole filesystem. |
| Windows | A dedicated service account (not LocalSystem) whose only privilege is `SeBackupPrivilege`. It reads everything by privilege and has no write permission on user files by ACL; `SeRestorePrivilege`, the write-side twin, is not in its token. |
| macOS | No read-only view for a root daemon; layers 1 to 3 and the sandbox profile carry it. The weakest of the four. |

As built in milestone 3: an outside program runs only when the rules file names it by its full path, and is given a temporary copy in scratch. It is not confined yet: it runs with the agent's rights, so name only programs you trust with the files they open.

The aim is that external programs (7-Zip, FFmpeg) get the same treatment as the helper and are fed on a pipe or from the scratch folder; they never get a path under a scan root.

Cost: one process boundary per container file, and the handle-passing code is per platform. The helper is long-lived and takes many files, so the cost is a pipe message, not a process start.

## Between machines (milestone 5)

- Agents connect out to the hub. The hub never connects to an agent and holds no credential for any machine.
- **Pairing.** The agent connects to the address the user typed and both make a key nobody else has (Noise `NN`). From it each works out the same six digits. Somebody in between would have two connections with different numbers, and since each side commits to its share before it sees the other's, only a guess (one in a million) makes them agree. The hub shows the computer and its number on the Computers page and holds the line for 15 minutes; only somebody who is signed in can let it in, and a form from another site is refused. Then the agent gets the hub's public key and a key of its own. Anybody on the network can knock: at most 8 wait at once, and what they call themselves is only ever text.
- The page an agent is told to open can only be a web address; the app opens nothing else.
- After a sync the hub tells the computer where else **its own** files are, on the NAS and on other computers, by path (at most ten places for each). Beyond that it hears of other files only through the copy of the index (below), which the hub's user can turn off for it.
- A computer can ask the hub to read files in full, by a digest of samples: only its own index says which those may be, and it is told nothing but the SHA-256 of files it has a copy of.
- **Cleanup scripts** hold file names from the disks, so every text in them is quoted for the shell it is for; PowerShell's quotes include the curly ones. They are written to the app's own folder and never run by it.
- **Clearing** a computer out deletes its key, its database, and its rows in the combined index.
- **Later connections** (Noise `NKpsk0`) prove both sides and have fresh session keys. The agent's key is in `hub.json` beside its database, the hub's private key and those of the agents in `computers.json`, each for its own account only (on Windows, the user's own folder).
- A paired computer writes only to its own database on the hub, and in the combined index only to its own volumes. A volume belongs to the first machine that sent it.
- The hub takes these connections itself and not in the part that is shut in: before the handshake is done, a stranger reaches some hundred lines of safe Rust and the `snow` crate. At most 64 at once, since each computer keeps one open to hear of news, and each with 15 seconds to prove itself.
- An agent sends metadata and hashes. File contents never leave the machine that holds them.
- A compromised hub can read the index. It cannot read file contents, and it cannot delete anything without the signing key and a plan the agent validates against its own disk.

**The index of all, on every computer (2026-12-24).** Each paired computer gets a copy of the hub's combined index, so it holds the names, sizes and checksums of the files on every other one. The hub's user can turn that off for a computer on the Computers page; it then deletes its copy the next time it hears from the hub. A copy that somebody made of it before is out of reach.

## Plans (phase 3)

- The hub signs each plan with its Ed25519 key; an agent acts only on a plan with a valid signature, and only on its own files.
- Before each removal the agent re-checks that the file still matches the hash in the plan and that the verified copy still exists.
- The scanning service never holds write access (see above), so carrying out a plan is a different program run at a different privilege, not a mode of the scanner.

### Decided on 2026-12-24: a script the user runs

Nothing in the system holds the right to delete. A cleanup list becomes a script that the user can read, runs in their own session, and answers a question of before it begins.

- It checks each file again right before it goes: size and SHA-256, that what stays is there with its size and date, that the two are not one file under two names, and that nothing in a folder of junk changed since. A link is never followed or removed.
- Files go to the recycle bin. Where there is none they are left, unless the user asked for deleting for good.
- Names from the disks are quoted for each shell and are never commands (`controller/src/script.rs`, tested with quotes of every kind, `$` and brackets).
- A folder goes as a whole only when all of it is junk by its name, such as `node_modules`. Where only some files of a folder are junk, the list has those files.

## The console (milestone 7)

- One password, stored as an Argon2id hash, chosen on the first visit by whoever comes first. Nothing is scanned until it is set, so that visitor finds nothing. (Sign-in links and passkeys were considered and dropped as too much to set up, 2026-12-23.) A password file that cannot be read lets nobody in and does not bring the first visit back.
- Scanned files are only ever read in phases 1 and 2. The console can start, stop and plan scans.
- A password is reset with `nasdedup-hub reset-password` inside the container: whoever can `docker exec` on the node is already its administrator.
- A browser cannot speak Noise, so the web console goes through the user's reverse proxy, which holds the certificate (decided 2026-12-22). The hub serves the console as plain HTTP on its own port, separate from the agent port.
- That port binds to localhost by default; the user sets the address the proxy reaches it on. Anyone who can reach the port directly bypasses TLS, not the login, so on the NAS it should be published to the proxy only.
- **The half on the network is apart.** The hub runs as root and reads every file, so a second process takes the requests (`front.rs`): it is handed the listening socket, shuts itself in an empty root folder under an account of its own (65533) without capabilities, and turns HTTP into questions to the hub. It has no file, no index and no list of accounts. Taken over, it could see what people who are signed in send and get, use their sessions, and reach the network. If it cannot be shut in, the hub does not start. This is done as root on Linux; elsewhere both halves are one process of an ordinary user.
- The session cookie is `HttpOnly` and `SameSite=Strict`, and `Secure` with an `https://` address in `--url`, which the user sets when a proxy with a certificate is in front. No header of a proxy is believed, but for `X-Forwarded-Host` when a form's origin is checked, which no form can set.
- The pages have no script and the browser is told to run none. Names from the disks are escaped. After five wrong passwords an address has to wait, longer each time; behind a proxy all share its address.
- The password's hash is in `accounts.json` beside the index, sessions are a file each in `sign-in`, named by the hash of their secret (`0600`). A session lasts a year, or 90 days without use, and over restarts. A new password ends them all, and so does `nasdedup-hub sign-out`.
- The desktop shell does not use this path: it pairs like an agent.

**Files on the pages (2026-12-24).** Somebody who is signed in can look at pictures and play sound and video of the hub's own shares. Only a file that is in the index is served, by its place there and not by a path from outside, never through a link, and only when its ending is one of a short list that no browser runs. The answers forbid the browser to guess another kind. The part that is on the network still opens no file: the bytes come from the hub.

## The index at rest

- Each database is readable only by the service account (`0600`, or an ACL for LocalSystem and Administrators on Windows).
- The hub's database, pairing keys and signing key live in `/data`, which on the NAS is one folder to protect and back up.
