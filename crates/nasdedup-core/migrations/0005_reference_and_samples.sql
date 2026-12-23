-- Milestone 6: what counts as the reference set, and samples of large files.

-- A volume (path '') or a folder on it. The nearest mark above a file decides, so a folder can
-- be taken out of a reference volume, or be one on a volume that is not.
CREATE TABLE reference_marks (
    volume_id    TEXT NOT NULL,
    path         TEXT NOT NULL,
    is_reference INTEGER NOT NULL,
    PRIMARY KEY (volume_id, path)
);

-- SHA-256 of a file's size and of three pieces of it. Files that differ here are different;
-- files that agree are likely the same, which only a full hash makes certain. A row belongs to
-- one version of a file, as entries do.
CREATE TABLE samples (
    entry_id INTEGER PRIMARY KEY,
    sample   BLOB NOT NULL
);

CREATE INDEX samples_sample ON samples (sample);
