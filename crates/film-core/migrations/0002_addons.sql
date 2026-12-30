CREATE TABLE addons (
    id TEXT PRIMARY KEY,
    profile_id INTEGER NOT NULL DEFAULT 1,
    position INTEGER NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    -- NULL after a restore: the link is a secret, so it is not part of a backup file.
    link_sealed BLOB,
    manifest_sealed BLOB NOT NULL,
    added_at INTEGER NOT NULL,
    refreshed_at INTEGER NOT NULL
) STRICT;
