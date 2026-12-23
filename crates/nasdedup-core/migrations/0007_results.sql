-- Milestone 7: reports that take too long to be worked out for every look at them. Each is made
-- after a scan and kept until the next one is.
CREATE TABLE results (
    name    TEXT PRIMARY KEY,
    made_at INTEGER NOT NULL,
    body    TEXT NOT NULL
);
