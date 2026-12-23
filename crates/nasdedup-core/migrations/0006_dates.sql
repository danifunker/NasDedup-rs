-- Milestone 7: dates that help to tell where a file came from. They back up a match of contents
-- and never make one.

-- When a file was put where it is, which for one out of an archive is mostly when it was
-- unpacked. NULL where the file system or the kernel does not say.
ALTER TABLE entries ADD COLUMN created_ns INTEGER;

ALTER TABLE members ADD COLUMN created_ns INTEGER;

-- 1 when mtime_ns and created_ns are by a clock whose time zone the archive does not state.
ALTER TABLE members ADD COLUMN local_time INTEGER NOT NULL DEFAULT 0;
