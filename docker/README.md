# The NasDedup hub on a Synology NAS

Everything NasDedup does on the NAS. Today that is looking at the NAS's own shares every night, writing a report, and showing the result in a browser; taking in the other computers' indexes will be added. It cannot change your files: the volume is mounted read-only.

It is one container. The program that reads the shares runs with the rights it needs for that; what takes web requests, and what opens archives, are processes of their own that are shut in an empty folder without any rights.

CI runs these very files in Docker, with a made-up `/volume1`. On a real DS920+ scanning works (2026-12-23); opening archives and the web pages have not been seen there yet.

## Set it up

You need Container Manager (from Package Center) or Portainer, and a NAS with an Intel or AMD processor, such as the DS920+.

1. Make the folder for the index and the report, the only one the container can write to. In a terminal on the NAS (SSH):

   ```bash
   mkdir -p /volume1/docker/nasdedup-hub/data
   ```
2. Open `compose.yml` from this folder in a text editor. If your shares are not on `/volume1` (File Station shows it under Properties), change that everywhere in the file.
3. Start it. The image, with the program in it, is downloaded from `ghcr.io/danifunker/nasdedup-hub`.
   - **Portainer:** **Stacks**, **Add stack**, **Web editor**. Name it `nasdedup-hub` and paste `compose.yml`.
   - **Container Manager:** copy `compose.yml` into `docker/nasdedup-hub`. Then **Project**, **Create**, name it `nasdedup-hub` and choose that folder. No web portal is needed.
4. Open `http://<your NAS>:8420`. It asks for a password, then which shared folders to check and when, and shows how to add your computers. The first round starts once the folders are chosen; **Settings** and the container's log show what it does. The hub also keeps a log of its own in `data/logs`, a file for each day of the last week, which stays when the container is replaced. **Settings** has them to download, and how much is to be logged.

## The web pages

They are at `http://<your NAS>:8420`. The first visit asks you to choose a password, and **nothing is scanned until you have and the folders are chosen**. Do it right after the start: whoever comes first chooses. A browser then stays signed in for a year, or until it has not been used for 90 days.

Forgot it? In a terminal on the NAS, or in Portainer under the container's **Console** without the first four words:

```bash
sudo docker exec nasdedup-hub nasdedup-hub reset-password
```

That prints a new password and signs every browser out. `nasdedup-hub sign-out` only signs them out, for when a device is lost.

On the page **Settings** you start a check, stop one, see how far it is, and choose the time it starts every day, or that it starts only when you ask. The shared folders are changed there too, and the detailed pages are behind **Advanced**. What you choose there goes before `--at` in `compose.yml`.

**Full check** there reads every file from beginning to end, and says beforehand how much that is. **Reading overnight** spreads it: after the nightly check, files that look the same are read in full, or everything, until the time you set, and the next night goes on. What is read in full is looked into as well: archives, disk images, songs, videos and pictures. So after enough nights of everything, all that a full check finds is there. What is chosen there goes before `--confirm` and `--until`.

Paths can be shown as you would type them on the NAS itself, on Windows, a Mac or Linux: **Show paths as**, above each table. Click a duplicate to see all of them at once. The NAS's name in them is its own, from `/etc/hostname`, with `.local` behind it; `--nas-name=...` in the command sets another.

Nothing on them changes your files. They speak plain HTTP, so what crosses your network can be read there: do not forward the port to the internet. Away from home, use a VPN. With DSM's reverse proxy (Control Panel, Login Portal, Advanced) and its certificate in front of port 8420, add its address to the command: `--url=https://nas.example`.

### Damaged files

A disk can damage a file without anybody noticing. So a share of all files is read again every night, after the check, until all came by once a month; **Settings** has other choices, and `--recheck=DAYS` does the same in the command. No file is begun after the time set for reading overnight, or 07:00. A file whose contents changed though nobody wrote to it, or that cannot be read any more, is listed under **Damaged files** with where a good copy is. Nothing is repaired: copy the good one back yourself, or take it from a snapshot or backup.

Only files that were read from beginning to end once can be checked, so choose **Everything** under **Reading overnight** if all are to be. Where a shared folder has data checksums turned on, DSM's own data scrubbing finds damage too, and may repair it.

### Cleaning up

Tick what you do not need on the pages of what was found, and it goes on a list under **Cleanup lists**. **Compare** shows the files beside each other first: pictures, and sound and video to play. A list becomes a script for whichever computer you want to run it on: PowerShell, Git Bash or WSL on Windows, a terminal on a Mac or Linux, or the NAS itself over SSH. For each shared folder you can say what it is called there, such as `M:\` or `/mnt/nas/media`.

The script asks before it begins, checks every file again, goes on when one fails, and writes a log. Try it with `-CheckOnly` (PowerShell) or `--check-only` (bash) first. Files of the NAS go to the recycle bin of their share, so turn that on: Control Panel, Shared Folder, Edit, Enable Recycle Bin. Where there is none, files are left alone unless you ask for deleting for good.

## Your other computers

Each computer scans its own files and sends the hub what it found: names, sizes, dates and checksums, never what is in a file. Copies on two computers are then found, also when the NAS has none.

1. Start the NasDedup app on the computer and say that you have a NAS. Enter its name, such as `nas.local`. On the command line: `nasdedup hub pair nas.local`.
2. It shows a link to the hub's **Computers** page and a number. Open the page, check that it shows the same number, and press **Approve**. The computer waits for 15 minutes.
3. Choose the folders to check. The app then says which of its files are on the NAS already, twice on the computer, on another computer, or nowhere else. On the command line, `nasdedup hub sync` sends what changed and `nasdedup show whereabouts` sums it up; `nasdedup service` syncs after every round.

The connection is encrypted and uses port 8425. **Clear** on the same page forgets a computer and deletes everything it sent; nothing on the computer changes. Network drives are not sent: the NAS lists its own files. Each computer has its own database in the data folder (`computers/`).

## Update it

Every change on the main branch that passes the tests becomes a new `latest` image. In Portainer: the stack, **Editor**, **Update the stack**, with **Re-pull image** on. Or on the NAS:

```bash
sudo docker pull ghcr.io/danifunker/nasdedup-hub:latest
```

and then recreate the container. What was recorded stays in `data`. To stay on one build or go back, put its date in `compose.yml` instead of `latest`.

## Scanning the NAS is optional

`--shares=/volume1` in `compose.yml` turns it on. For a NAS you want it: it is what the other computers will be compared with. A hub on a machine without files of its own leaves the line out (and has nothing to do until it can receive).

## What is scanned, and what is left out

Every share on the volume, home folders included. The volume is listed again each night, so a new share is scanned without being named.

Always left out: folders whose name begins with `@` or `#` directly on the volume, which are Synology's own (`@docker`, `@appstore`, `@database`), `@eaDir`, `@tmp`, `#recycle` and `#snapshot` everywhere, and this project's `data` folder.

To leave out more, add lines to `compose.yml`:

```
- --exclude=/volume1/downloads       # this share, or a folder in it
- --exclude=node_modules             # every folder with this name, anywhere
- --exclude=homes/*/cache            # this folder in everybody's home
```

Upper and lower case count. Put a line with a space in its name in quotes: `- "--exclude=/volume1/Time Machine"`. Folders that are named like backups, such as `Time Machine` and `ActiveBackupforBusiness`, are not ticked on the setup page: they hold backups in pieces of their own, which take long to read and say little.

A change counts from the next round; stop and start the project to apply it. What is left out from then on also leaves the report. No file is touched.

## What it does

- The first round starts once the setup on the web pages is done and runs until it is finished, however long that takes. No second round starts meanwhile; nightly times that pass are skipped.
- Later rounds start at the time in `--at` and only look for what changed.
- If the NAS restarts in the middle, the round starts again when it is back. What was recorded is kept, so that goes faster.
- It reads names, sizes and dates, and then three small pieces of the files that have the same size as another. To make sure of likely copies it can read them in full: see `--confirm` in `compose.yml`. With `--until` it begins no further file after that time, but finishes those it is reading, which can take hours for very large ones. A round that is not that far before then leaves this step to the next night.

## The report

After each round, in `docker/nasdedup-hub/data/report`:

- `report.html` - open it in a browser. The 500 largest finds, and anything that went wrong.
- `duplicates.csv` - up to 100,000 of them, for a spreadsheet, with the first hundred places of each. The column `copies` says how many there are.

They list the names of files on every share that is scanned. Whoever can open the `docker` share can read them.

For more, open a terminal in the container (Portainer: the container, **Console**; Container Manager: the container, **Action**, **Open terminal**):

```
nasdedup-hub show duplicates
nasdedup-hub show errors 1
```

## Try it on a few files first

`compose.test.yml` runs the same program on one small folder, `Software/NASTest`, and reads everything in it. It has its own index and report, and can run beside the real one.

1. Make the files on a PC with `scripts/nas-test-set.py` (about 1 GB, all free to use) and copy the folder to the `Software` share.
2. Make the folder for the index:

   ```bash
   mkdir -p /volume1/docker/nasdedup-hub-test/data
   ```
3. Add a second stack, `nasdedup-hub-test`, from `compose.test.yml`. Its web pages are at port 8421, and the first visit there does the setup and starts the scan.

It is done within minutes. `README.txt` among the files says which copies the report must name. To run it again from nothing, stop it and empty that `data` folder.

## Good to know

- Read-only holds for the volume itself. What is mounted inside it, such as an encrypted share that is open, may not be covered on the old kernel of a NAS; there it is only the program that never writes.
- A path that does not exist stops the start with an error; no folder is created.
- Stopping the project is safe at any time.
