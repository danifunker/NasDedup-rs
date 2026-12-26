-- Looking through what is there more than once: which copy each file goes for, which folder the user
-- would rather keep, and what is left out of the lists.

-- The copy that stays when a file goes: one of this index, or one the hub told of.
ALTER TABLE findings ADD COLUMN stays INTEGER;
ALTER TABLE findings ADD COLUMN there INTEGER;
INSERT INTO meta (key, value) VALUES ('whereabouts_outdated', '1') ON CONFLICT (key) DO NOTHING;

-- Folders whose copies stay, for one view only. The highest `rank` was chosen last, and counts first.
CREATE TABLE view_keeps (
    view      TEXT NOT NULL,
    volume_id TEXT NOT NULL,
    path      TEXT NOT NULL,
    rank      INTEGER NOT NULL,
    PRIMARY KEY (view, volume_id, path)
);

-- Named lists of files and folders not to show, one pattern on each line. Scans know nothing of them.
CREATE TABLE leave_outs (
    list_id  INTEGER PRIMARY KEY,
    name     TEXT NOT NULL,
    patterns TEXT NOT NULL
);
