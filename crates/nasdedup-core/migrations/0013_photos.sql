-- Pictures that are much alike, and how much: their detail, the whole, and how far apart brightness
-- and colours are. Those that are not alike are not here.
CREATE TABLE photo_pairs (
    one    BLOB NOT NULL,
    other  BLOB NOT NULL,
    detail REAL NOT NULL,
    whole  REAL NOT NULL,
    tone   REAL NOT NULL,
    colour REAL NOT NULL,
    PRIMARY KEY (one, other)
);
CREATE INDEX photo_pairs_other ON photo_pairs (other);

-- Pictures that were compared with all others in here.
CREATE TABLE photo_seen (content_hash BLOB PRIMARY KEY);
