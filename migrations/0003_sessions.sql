-- Web sessions, in the layout tower-sessions-sqlx-store's SqliteStore reads and writes.
CREATE TABLE tower_sessions (
    id          TEXT PRIMARY KEY NOT NULL,
    data        BLOB NOT NULL,
    expiry_date INTEGER NOT NULL
);
