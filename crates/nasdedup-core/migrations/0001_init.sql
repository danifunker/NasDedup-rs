-- Milestone 1 schema: the tables a level 0-2 scan fills. Portable SQL only
-- (INTEGER / TEXT / BLOB, no SQLite-specific types), so Postgres can take it later.
-- Timestamps are Unix seconds; file times are nanoseconds since the Unix epoch.

CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE machines (
    machine_id    TEXT PRIMARY KEY,
    hostname      TEXT NOT NULL,
    os            TEXT NOT NULL,
    arch          TEXT NOT NULL,
    agent_version TEXT NOT NULL,
    enrolled_at   INTEGER
);

-- Keyed by the volume's own ID, never by machine, so an external drive is one volume everywhere.
CREATE TABLE volumes (
    volume_id       TEXT PRIMARY KEY,
    identified      INTEGER NOT NULL DEFAULT 1,
    label           TEXT,
    filesystem      TEXT,
    mount_point     TEXT,
    capacity        INTEGER,
    free            INTEGER,
    last_machine_id TEXT,
    last_scan_id    INTEGER
);

CREATE TABLE rules (
    rules_id   INTEGER PRIMARY KEY,
    version    TEXT NOT NULL UNIQUE,
    body       TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE scans (
    scan_id     INTEGER PRIMARY KEY,
    machine_id  TEXT NOT NULL,
    volume_id   TEXT NOT NULL,
    root_path   TEXT NOT NULL,
    started_at  INTEGER NOT NULL,
    ended_at    INTEGER,
    rules_id    INTEGER NOT NULL,
    status      TEXT NOT NULL,
    completed   INTEGER NOT NULL DEFAULT 0,
    error_count INTEGER NOT NULL DEFAULT 0,
    verify      TEXT,
    stats       TEXT
);

-- Directory paths are stored once, relative to the volume root with '/' separators
-- ('' is the root). Entries hold a dir_id and a name, not a full path string.
CREATE TABLE dirs (
    dir_id    INTEGER PRIMARY KEY,
    volume_id TEXT NOT NULL,
    path      TEXT NOT NULL,
    UNIQUE (volume_id, path)
);

-- One row per distinct content.
CREATE TABLE content (
    sha256        BLOB PRIMARY KEY,
    size          INTEGER NOT NULL,
    detected_type TEXT,
    first_scan    INTEGER NOT NULL
);

-- One row per version of a path. A row is live while deleted_in_scan IS NULL;
-- rows are ended, never deleted, so any two scans can be compared.
-- end_reason: deleted, changed, moved, excluded, rolled-up, silent-change.
CREATE TABLE entries (
    entry_id        INTEGER PRIMARY KEY,
    parent_entry    INTEGER,
    volume_id       TEXT NOT NULL,
    dir_id          INTEGER NOT NULL,
    name            TEXT NOT NULL,
    kind            TEXT NOT NULL,
    size            INTEGER NOT NULL DEFAULT 0,
    allocated_size  INTEGER,
    mtime_ns        INTEGER,
    ctime_ns        INTEGER,
    file_id         TEXT,
    nlink           INTEGER,
    owner           TEXT,
    detected_type   TEXT,
    content_hash    BLOB,
    crc32           INTEGER,
    scan_level      INTEGER NOT NULL,
    first_scan      INTEGER NOT NULL,
    last_scan       INTEGER NOT NULL,
    deleted_in_scan INTEGER,
    end_reason      TEXT,
    handler_id      TEXT,
    handler_version INTEGER,
    rollup_bytes    INTEGER,
    rollup_files    INTEGER,
    incomplete      INTEGER NOT NULL DEFAULT 0,
    note            TEXT
);

CREATE INDEX entries_content  ON entries (content_hash);
CREATE INDEX entries_dir_name ON entries (dir_id, name);
CREATE INDEX entries_size_crc ON entries (size, crc32);
CREATE INDEX entries_parent   ON entries (parent_entry);
CREATE INDEX entries_file_id  ON entries (volume_id, file_id);

-- Every path a scan could not read, and every verify mismatch.
CREATE TABLE scan_errors (
    scan_id INTEGER NOT NULL,
    path    TEXT NOT NULL,
    kind    TEXT NOT NULL,
    message TEXT NOT NULL
);

CREATE INDEX scan_errors_scan ON scan_errors (scan_id);
