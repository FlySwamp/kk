-- Times are Unix milliseconds. Blobs named *_sealed are encrypted (see secret.rs).

CREATE TABLE app_state (
    key TEXT PRIMARY KEY,
    value_sealed BLOB NOT NULL
) STRICT, WITHOUT ROWID;

-- Answers already given to a POST, replayed when the same Idempotency-Key comes back.
CREATE TABLE idempotency (
    key TEXT NOT NULL,
    route TEXT NOT NULL,
    status INTEGER NOT NULL,
    body_sealed BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (key, route)
) STRICT;

CREATE TABLE client_state (
    profile_id INTEGER NOT NULL DEFAULT 1,
    client TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, client, key)
) STRICT, WITHOUT ROWID;
