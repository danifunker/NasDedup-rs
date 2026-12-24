-- What the user said about two songs, by the contents of their files. It counts more than what
-- the program finds, and goes with the contents wherever they are.
CREATE TABLE song_answers (
    one         BLOB NOT NULL,
    other       BLOB NOT NULL,
    same        INTEGER NOT NULL,
    answered_at INTEGER NOT NULL,
    PRIMARY KEY (one, other)
);

-- How alike two songs are, so that each two are compared once: percent of the one that is in the
-- other and the other way round, and how well it fits.
CREATE TABLE song_pairs (
    one    BLOB NOT NULL,
    other  BLOB NOT NULL,
    first  INTEGER NOT NULL,
    second INTEGER NOT NULL,
    fit    REAL NOT NULL,
    PRIMARY KEY (one, other)
);
CREATE INDEX song_pairs_other ON song_pairs (other);
