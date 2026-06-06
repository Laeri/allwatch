-- allwatch SQLite schema (see store/migrations.rs for versioning).

CREATE TABLE IF NOT EXISTS watch_sources (
    id                INTEGER PRIMARY KEY,
    path              TEXT NOT NULL UNIQUE,   -- canonical root path
    label             TEXT NOT NULL,
    kind              TEXT NOT NULL,          -- 'explicit' | 'discovered' | 'additional'
    is_git_repo       INTEGER NOT NULL DEFAULT 0,
    respect_gitignore INTEGER NOT NULL DEFAULT 1,
    active            INTEGER NOT NULL DEFAULT 1,
    created_at        INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS files (
    id            INTEGER PRIMARY KEY,
    source_id     INTEGER NOT NULL REFERENCES watch_sources(id) ON DELETE CASCADE,
    rel_path      TEXT NOT NULL,              -- '/'-normalized, relative to source root
    abs_path      TEXT NOT NULL,              -- canonical absolute path
    first_seen_at INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    deleted       INTEGER NOT NULL DEFAULT 0, -- 1 = currently absent on disk
    UNIQUE(source_id, rel_path)
);
CREATE INDEX IF NOT EXISTS idx_files_source ON files(source_id);

-- Content-addressed, deduped, zstd-compressed blobs.
CREATE TABLE IF NOT EXISTS blobs (
    hash        BLOB PRIMARY KEY,             -- 32-byte blake3 digest
    size_orig   INTEGER NOT NULL,             -- uncompressed length
    size_stored INTEGER NOT NULL,             -- compressed length (== content length)
    zstd_level  INTEGER NOT NULL,
    content     BLOB NOT NULL,                -- zstd-compressed bytes
    refcount    INTEGER NOT NULL DEFAULT 0,   -- number of revisions referencing this blob
    is_binary   INTEGER NOT NULL DEFAULT 0,   -- 1 = content sniffed as binary (NUL byte)
    created_at  INTEGER NOT NULL
);

-- Logical groups of revisions captured together (auto-coalesced bursts), plus
-- user labels and system markers. A revision belongs to at most one change set.
CREATE TABLE IF NOT EXISTS change_sets (
    id          INTEGER PRIMARY KEY,
    captured_at INTEGER NOT NULL,
    kind        TEXT NOT NULL,                 -- 'auto' | 'user-label' | 'system'
    label       TEXT,                          -- name for user/system sets; NULL for 'auto'
    note        TEXT,
    origin      TEXT NOT NULL DEFAULT 'external', -- 'external' | 'restore' | 'scan'
    pinned      INTEGER NOT NULL DEFAULT 0      -- 1 = member revisions are exempt from GC
);
CREATE INDEX IF NOT EXISTS idx_cs_time ON change_sets(captured_at);

CREATE TABLE IF NOT EXISTS revisions (
    id            INTEGER PRIMARY KEY,
    file_id       INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    blob_hash     BLOB REFERENCES blobs(hash),  -- NULL = deletion marker
    captured_at   INTEGER NOT NULL,             -- unix seconds (event time)
    mode_bits     INTEGER,                      -- unix permission bits if known
    event_kind    TEXT NOT NULL,                -- initial|create|modify|delete|rename
    size_orig     INTEGER NOT NULL DEFAULT 0,
    change_set_id INTEGER REFERENCES change_sets(id) ON DELETE SET NULL,
    old_rel_path  TEXT                          -- previous path; set only for 'rename'
);
CREATE INDEX IF NOT EXISTS idx_rev_file_time ON revisions(file_id, captured_at DESC);
CREATE INDEX IF NOT EXISTS idx_rev_blob      ON revisions(blob_hash);
CREATE INDEX IF NOT EXISTS idx_rev_time      ON revisions(captured_at);
CREATE INDEX IF NOT EXISTS idx_rev_changeset ON revisions(change_set_id);

-- Keep blob.refcount in sync when revisions are removed (retention/eviction/cascade).
-- Inserts increment refcount in code; deletes decrement here.
CREATE TRIGGER IF NOT EXISTS trg_rev_delete AFTER DELETE ON revisions
WHEN OLD.blob_hash IS NOT NULL
BEGIN
    UPDATE blobs SET refcount = refcount - 1 WHERE hash = OLD.blob_hash;
END;

-- gitignore re-include allowlist (NULL source_id = global).
CREATE TABLE IF NOT EXISTS track_overrides (
    id         INTEGER PRIMARY KEY,
    source_id  INTEGER REFERENCES watch_sources(id) ON DELETE CASCADE,
    glob       TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_overrides_unique
    ON track_overrides(IFNULL(source_id, -1), glob);

-- Daemon bookkeeping: change_seq, last_gc_at, last_vacuum_at, ...
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
