-- Teams the user follows, in the order they were chosen.
CREATE TABLE followed_teams (
    profile_id INTEGER NOT NULL DEFAULT 1,
    team_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (profile_id, team_id)
) STRICT;
