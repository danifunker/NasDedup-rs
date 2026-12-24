-- Finding files that were damaged on the disk: each is read again now and then.

-- When a file was last read in full and still was what the index says. One without a row was last
-- read when it came into the index.
CREATE TABLE rechecks (
    entry_id   INTEGER PRIMARY KEY,
    checked_at INTEGER NOT NULL
);

-- Files that are not what they were, though nothing says that somebody changed them. `entry_id` is
-- the file as it is now; with `readable` 0 it could not be read any more. A row counts as long as
-- that entry is live: whoever puts the good file back ends it.
CREATE TABLE damage (
    entry_id INTEGER PRIMARY KEY,
    expected BLOB NOT NULL,
    readable INTEGER NOT NULL,
    found_at INTEGER NOT NULL
);
