-- Milestone 5: one machine's index in another's. The same tables serve both sides.

-- What this machine's hub has: a digest of each folder, volume and listing as it was last sent.
-- What has another digest now is sent again.
CREATE TABLE sync_folders (
    dir_id INTEGER PRIMARY KEY,
    digest BLOB NOT NULL
);

CREATE TABLE sync_volumes (
    volume_id TEXT PRIMARY KEY,
    digest    BLOB NOT NULL
);

CREATE TABLE sync_listings (
    content_hash    BLOB PRIMARY KEY,
    handler_version INTEGER NOT NULL
);

-- Sizes the hub has on another machine too. `compare` samples the files here that have one.
CREATE TABLE wanted_sizes (
    size INTEGER PRIMARY KEY
);

-- The hub's side: the last batch stored of each machine that sends its index.
CREATE TABLE senders (
    machine_id TEXT PRIMARY KEY,
    received   INTEGER NOT NULL,
    last_sync  INTEGER NOT NULL
);
