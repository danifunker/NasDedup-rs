-- Videos that have something in common: percent of the one that is in the other and the other way
-- round, and how sure it is. Those with nothing in common are not here.
CREATE TABLE video_pairs (
    one    BLOB NOT NULL,
    other  BLOB NOT NULL,
    first  INTEGER NOT NULL,
    second INTEGER NOT NULL,
    score  REAL NOT NULL,
    PRIMARY KEY (one, other)
);
CREATE INDEX video_pairs_other ON video_pairs (other);

-- Videos that were compared with all others in here.
CREATE TABLE video_seen (content_hash BLOB PRIMARY KEY);
