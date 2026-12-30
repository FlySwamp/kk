-- What the user watches, decides and chooses. Times are Unix milliseconds.

-- Orders what the user did, whatever the clock of the computer says: it only grows.
CREATE TABLE ranks (
    only_one INTEGER PRIMARY KEY CHECK (only_one = 1),
    last INTEGER NOT NULL
) STRICT;
INSERT INTO ranks VALUES (1, 0);

-- One row for each playback, or for each video marked as watched by hand. This is the history:
-- everything else (watched or not, where to resume, tastes) is computed from it.
CREATE TABLE viewings (
    id TEXT PRIMARY KEY,
    profile_id INTEGER NOT NULL DEFAULT 1,
    type TEXT NOT NULL,
    title_id TEXT NOT NULL,
    video_id TEXT NOT NULL,
    season INTEGER,
    episode INTEGER,
    -- 0 until the player gives news: a video that never started is not history.
    rank INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'paused',
    position_ms INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    -- Where the credits start, when a service knows it.
    credits_ms INTEGER,
    -- The parts really played, as JSON: [[from, to], ...], sorted and apart.
    seen TEXT NOT NULL DEFAULT '[]',
    -- `seen` and `finished` when the messages were cleaned, and the number of the last one.
    base TEXT NOT NULL DEFAULT '[]',
    base_finished INTEGER NOT NULL DEFAULT 0,
    base_n INTEGER NOT NULL DEFAULT 0,
    finished INTEGER NOT NULL DEFAULT 0,
    by_hand INTEGER NOT NULL DEFAULT 0,
    -- Episodes started in a row without the user touching anything.
    chain INTEGER NOT NULL DEFAULT 0,
    -- The source played, to start again at once and to keep the same quality.
    source_sealed BLOB,
    -- The user picked this source: it counts more than the settings.
    picked INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX viewings_by_title ON viewings (profile_id, type, title_id, rank);
CREATE INDEX viewings_by_rank ON viewings (profile_id, rank);

-- The messages of the player, kept a day: they can arrive late, twice or in disorder.
CREATE TABLE beats (
    viewing_id TEXT NOT NULL REFERENCES viewings (id) ON DELETE CASCADE,
    n INTEGER NOT NULL,
    at_ms INTEGER NOT NULL,
    position_ms INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    speed REAL NOT NULL,
    PRIMARY KEY (viewing_id, n)
) STRICT, WITHOUT ROWID;

-- What the user decided about a title.
CREATE TABLE decisions (
    profile_id INTEGER NOT NULL DEFAULT 1,
    type TEXT NOT NULL,
    title_id TEXT NOT NULL,
    -- My list. Both absent when the title is not in it.
    listed_at INTEGER,
    listed_rank INTEGER,
    -- like, dislike or not_for_me.
    feedback TEXT,
    feedback_at INTEGER,
    -- Out of "continue" until something newer happens.
    dismissed_rank INTEGER,
    -- Removed from the history: not to be suggested.
    forgotten INTEGER NOT NULL DEFAULT 0,
    -- Sound and subtitles chosen in the player, as JSON.
    tracks TEXT,
    PRIMARY KEY (profile_id, type, title_id)
) STRICT, WITHOUT ROWID;

-- What a list needs to show a title without Internet. Sealed: a poster address can hold a key.
CREATE TABLE titles (
    type TEXT NOT NULL,
    id TEXT NOT NULL,
    title_sealed BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (type, id)
) STRICT, WITHOUT ROWID;

-- New episodes already announced.
CREATE TABLE announced (
    profile_id INTEGER NOT NULL DEFAULT 1,
    type TEXT NOT NULL,
    title_id TEXT NOT NULL,
    video_id TEXT NOT NULL,
    announced_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, type, video_id)
) STRICT, WITHOUT ROWID;

-- Only the settings the user changed.
CREATE TABLE settings (
    profile_id INTEGER NOT NULL DEFAULT 1,
    id TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (profile_id, id)
) STRICT, WITHOUT ROWID;

-- Only the rows of the home page the user changed.
CREATE TABLE home_rows (
    profile_id INTEGER NOT NULL DEFAULT 1,
    id TEXT NOT NULL,
    position INTEGER,
    hidden INTEGER NOT NULL DEFAULT 0,
    name TEXT,
    PRIMARY KEY (profile_id, id)
) STRICT, WITHOUT ROWID;
