-- Milestone 3: what is inside archives. A listing belongs to a content hash, not to a path,
-- so ten copies of one archive share one listing, wherever they are. An archive inside an
-- archive is a member with a content hash and a containers row of its own.

-- One row per content that was opened, or looked at and claimed by no handler
-- (handler_id 'none', with the version of the whole set of handlers that declined it).
CREATE TABLE containers (
    content_hash    BLOB PRIMARY KEY,
    handler_id      TEXT NOT NULL,
    handler_version INTEGER NOT NULL,
    members         INTEGER NOT NULL,
    expanded_bytes  INTEGER NOT NULL,
    complete        INTEGER NOT NULL,
    note            TEXT,
    indexed_scan    INTEGER NOT NULL
);

-- content_hash is NULL when only the archive's own stored checksum (crc32) is known.
CREATE TABLE members (
    member_id      INTEGER PRIMARY KEY,
    container_hash BLOB NOT NULL,
    path           TEXT NOT NULL,
    kind           TEXT NOT NULL,
    size           INTEGER NOT NULL,
    mtime_ns       INTEGER,
    crc32          INTEGER,
    content_hash   BLOB,
    detected_type  TEXT,
    note           TEXT
);

CREATE INDEX members_container ON members (container_hash);
CREATE INDEX members_content   ON members (content_hash);
CREATE INDEX members_size_crc  ON members (size, crc32);
