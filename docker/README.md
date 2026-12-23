# The NasDedup hub on a Synology NAS

One container for everything NasDedup does on the NAS. Today that is looking at the NAS's own shares every night and writing a report; taking in the other computers' indexes and a web page will be added to the same container. It needs no other computer and no network yet. It cannot change your files: the shares are mounted read-only.

**Not tried on a real NAS yet.** It was tested on a PC under the same restrictions.

## Set it up

You need Container Manager (from Package Center) and a NAS with an Intel or AMD processor, such as the DS920+.

1. In the `docker` shared folder, make a folder `nasdedup-hub`. Copy into it:
   - `compose.yml` from this folder
   - `app/nasdedup-hub`, the Linux program (`x86_64-unknown-linux-gnu`)
   - an empty folder `data`
2. Open `compose.yml` in a text editor and check the shares: each has a block under `volumes`, and every one listed there is scanned. The names must be exactly those of your shares, upper and lower case included. Look up a share's volume in File Station, under Properties, if it is not `/volume1`.
3. In Container Manager, choose **Project**, then **Create**. Name it `nasdedup-hub`, choose the folder `docker/nasdedup-hub`, and use the `compose.yml` that is there. No web portal is needed.
4. It starts at once. The project's log shows what it does.

## Scanning the NAS is optional

`--shares=/shares` in `compose.yml` turns it on. For a NAS you want it: it is what the other computers will be compared with. A hub on a machine without files of its own leaves the line out (and has nothing to do until it can receive).

## What it does

- The first round starts right away and runs until it is finished, however long that takes. No second round starts meanwhile; nightly times that pass are skipped.
- Later rounds start at the time in `--at` and only look for what changed.
- If the NAS restarts in the middle, the round starts again when it is back. What was recorded is kept, so that goes faster.
- It reads names, sizes and dates, and then three small pieces of the files that have the same size as another. To make sure of likely copies it can read them in full: see `--confirm` in `compose.yml`. With `--until` it begins no further file after that time, but finishes those it is reading, which can take hours for very large ones. A round that is not that far before then leaves this step to the next night.

## The report

After each round, in `docker/nasdedup-hub/data/report`:

- `report.html` - open it in a browser. The 500 largest finds, and anything that went wrong.
- `duplicates.csv` - up to 100,000 of them, for a spreadsheet, with the first hundred places of each. The column `copies` says how many there are.

They list the names of files on every share that is scanned. Whoever can open the `docker` share can read them.

For more, open a terminal in the container (Container Manager, the container, **Action**, **Open terminal**):

```
/run/nasdedup/nasdedup-hub show duplicates
/run/nasdedup/nasdedup-hub show errors 1
```

## Good to know

- A path that does not exist stops the start with an error; no folder is created.
- Stopping the project is safe at any time.
- To update, stop the project, replace `app/nasdedup-hub`, and start it again.
