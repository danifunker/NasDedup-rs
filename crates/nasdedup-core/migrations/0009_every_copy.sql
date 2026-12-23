-- Milestone 7: every copy of every file, what the user wants to keep twice, and cleanup lists.

-- Files above 100 MiB are sampled in sixteen places from now on, so what was sampled in three says
-- nothing any more.
DELETE FROM samples WHERE entry_id IN (SELECT entry_id FROM entries WHERE size > 104857600);

-- From the hub: copies on other machines of files this one has, by contents or by sample. All of
-- them come anew when any changed.
CREATE TABLE other_copies (
    copy_id     INTEGER PRIMARY KEY,
    hash        BLOB,
    sample      BLOB,
    size        INTEGER NOT NULL,
    mtime_ns    INTEGER,
    computer    TEXT NOT NULL,
    on_hub      INTEGER NOT NULL,
    volume_id   TEXT NOT NULL,
    mount_point TEXT,
    filesystem  TEXT,
    path        TEXT NOT NULL
);
CREATE INDEX other_copies_hash   ON other_copies (hash);
CREATE INDEX other_copies_sample ON other_copies (sample);

-- And how many files of a size there are elsewhere, and how many of those can be compared how.
CREATE TABLE other_sizes (
    size         INTEGER PRIMARY KEY,
    files        INTEGER NOT NULL,
    unread       INTEGER NOT NULL,
    only_hashed  INTEGER NOT NULL,
    only_sampled INTEGER NOT NULL
);

-- What was worked out for each file of this machine: its group, and which are the same.
CREATE TABLE findings (
    entry_id INTEGER PRIMARY KEY,
    part     INTEGER NOT NULL,
    same     INTEGER NOT NULL,
    alike    INTEGER NOT NULL
);
CREATE INDEX findings_part ON findings (part);
CREATE INDEX findings_same ON findings (same);

-- Files the user wants in both places. Kind: file, folder or type (the ending, in `path`).
CREATE TABLE keep_both (
    kind      TEXT NOT NULL,
    volume_id TEXT NOT NULL,
    path      TEXT NOT NULL,
    PRIMARY KEY (kind, volume_id, path)
);

-- Files the user wants to be rid of, by name of a list. Nothing here is ever done by a scan.
CREATE TABLE cleanup_lists (
    list_id INTEGER PRIMARY KEY,
    name    TEXT NOT NULL,
    made_at INTEGER NOT NULL
);
CREATE TABLE cleanup_items (
    list_id   INTEGER NOT NULL,
    volume_id TEXT NOT NULL,
    path      TEXT NOT NULL,
    PRIMARY KEY (list_id, volume_id, path)
);
