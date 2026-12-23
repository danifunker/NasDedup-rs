-- Milestone 2: who owns what, where the space went, tags from the rules, and
-- which rolled-up folders are worth expanding.

-- entries.owner holds the raw ID (a UID or a SID), which only means something on one machine.
CREATE TABLE owners (
    machine_id TEXT NOT NULL,
    owner_id   TEXT NOT NULL,
    name       TEXT NOT NULL,
    PRIMARY KEY (machine_id, owner_id)
);

-- One row per scan. scanned_* count each set of hard links once.
CREATE TABLE space (
    scan_id           INTEGER PRIMARY KEY,
    volume_id         TEXT NOT NULL,
    taken_at          INTEGER NOT NULL,
    whole_volume      INTEGER NOT NULL,
    capacity          INTEGER,
    free              INTEGER,
    scanned_bytes     INTEGER NOT NULL,
    scanned_allocated INTEGER NOT NULL
);

-- What the platform knows about the rest. bytes is NULL when it is there but its size is not
-- known; in_scan says the scanned bytes already include it.
CREATE TABLE space_items (
    scan_id INTEGER NOT NULL,
    kind    TEXT NOT NULL,
    detail  TEXT NOT NULL,
    bytes   INTEGER,
    in_scan INTEGER NOT NULL,
    method  TEXT NOT NULL
);

CREATE INDEX space_items_scan ON space_items (scan_id);

CREATE TABLE tags (
    tag_id INTEGER PRIMARY KEY,
    glob   TEXT NOT NULL,
    tag    TEXT NOT NULL,
    reason TEXT NOT NULL,
    UNIQUE (glob, tag, reason)
);

CREATE TABLE entry_tags (
    entry_id INTEGER NOT NULL,
    tag_id   INTEGER NOT NULL,
    PRIMARY KEY (entry_id, tag_id)
);

ALTER TABLE entries ADD COLUMN rollup_allocated INTEGER;

-- Every rolled-up folder's size at every scan, so growth can be seen.
CREATE TABLE rollups (
    entry_id INTEGER NOT NULL,
    scan_id  INTEGER NOT NULL,
    bytes    INTEGER NOT NULL,
    files    INTEGER NOT NULL,
    PRIMARY KEY (entry_id, scan_id)
);

-- Why a rolled-up folder may be worth a closer look. Shown in reports, never acted on.
CREATE TABLE expansion_flags (
    scan_id  INTEGER NOT NULL,
    entry_id INTEGER NOT NULL,
    reason   TEXT NOT NULL,
    detail   TEXT NOT NULL,
    PRIMARY KEY (scan_id, entry_id, reason)
);
