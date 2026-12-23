-- Milestone 2: which drives come and go, and which folders a cloud service syncs.

-- Removable unless the user says otherwise: an absent removable volume is only "not connected".
ALTER TABLE volumes ADD COLUMN permanent INTEGER NOT NULL DEFAULT 0;

-- The ID the platform itself reported, which differs from volume_id when the user chose that
-- one, and is NULL when the platform had none.
ALTER TABLE volumes ADD COLUMN detected_id TEXT;
ALTER TABLE volumes ADD COLUMN last_seen_at INTEGER;

-- The service that syncs this folder ("OneDrive"), or NULL. Files have their folder's.
ALTER TABLE dirs ADD COLUMN sync_provider TEXT;
