-- Milestone 7: a cleanup list also takes files that only have a version of the same song, video or
-- picture elsewhere, and what may be tidied up.

-- Why it may go: 'same' (an identical copy stays), 'alike' (another version stays, which the user
-- chose) or 'junk' (nothing has to stay).
ALTER TABLE cleanup_items ADD COLUMN reason TEXT NOT NULL DEFAULT 'same';
-- For 'alike', the version that stays.
ALTER TABLE cleanup_items ADD COLUMN stays_volume TEXT;
ALTER TABLE cleanup_items ADD COLUMN stays_path TEXT;
-- A whole folder of junk.
ALTER TABLE cleanup_items ADD COLUMN is_folder INTEGER NOT NULL DEFAULT 0;
