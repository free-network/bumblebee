CREATE TABLE users (
    github_id INTEGER PRIMARY KEY,
    login     TEXT NOT NULL
);

CREATE TABLE mirrors (
    id              INTEGER PRIMARY KEY,
    owner_github_id INTEGER REFERENCES users(github_id),
    github_repo     TEXT NOT NULL,              -- owner/name
    installation_id INTEGER,                    -- GitHub App installation; NULL = github_url used as is
    github_url      TEXT,                       -- override (tests, operator mirrors)
    hive_url        TEXT NOT NULL,              -- hive://<owner key>/<name>
    direction       TEXT NOT NULL CHECK (direction IN ('github_to_hive', 'hive_to_github', 'both')),
    force           INTEGER NOT NULL DEFAULT 0,
    public          INTEGER NOT NULL DEFAULT 1,     -- listed on the status page (never when github_private)
    github_private  INTEGER NOT NULL DEFAULT 0,
    river_invite    TEXT,
    river_room      TEXT,
    paused          TEXT,                       -- reason, NULL = active
    last_sync_at    INTEGER,
    last_error      TEXT,
    UNIQUE (github_repo, hive_url)
);

CREATE TABLE refs_state (
    mirror_id  INTEGER NOT NULL REFERENCES mirrors(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,                   -- refs/heads/x, refs/tags/y
    github_sha TEXT,
    hive_sha   TEXT,
    synced_sha TEXT,                            -- both sides agreed on this at the last sync
    status     TEXT NOT NULL,                   -- ok | conflict
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (mirror_id, name)
);

CREATE TABLE status_page (
    id      INTEGER PRIMARY KEY CHECK (id = 1),
    version INTEGER NOT NULL
);
INSERT INTO status_page (id, version) VALUES (1, 0);
