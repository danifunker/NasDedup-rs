-- What a song or document is like, to find those that are the same work without being the same
-- file. Like a listing it belongs to a content hash; its handler and version are in containers.
CREATE TABLE looks (
    content_hash BLOB PRIMARY KEY,
    -- 'music' or 'document'
    kind         TEXT NOT NULL,
    -- JSON: songs::Facts or documents::Facts
    facts        TEXT NOT NULL,
    -- music: a Chromaprint fingerprint. document: see documents::print_of. Numbers of 32 bits,
    -- lowest byte first.
    print        BLOB NOT NULL
);
CREATE INDEX looks_kind ON looks (kind);
