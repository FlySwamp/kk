CREATE TABLE accounts (
    provider TEXT PRIMARY KEY,
    key_sealed BLOB NOT NULL,
    -- What the service says about it, as JSON.
    subscription TEXT NOT NULL,
    checked_at INTEGER NOT NULL
) STRICT;
