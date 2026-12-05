-- What a mirror announces on River, each on its own.
ALTER TABLE mirrors ADD COLUMN river_commits INTEGER NOT NULL DEFAULT 1;  -- new commits (and branch deletions)
ALTER TABLE mirrors ADD COLUMN river_tags    INTEGER NOT NULL DEFAULT 1;  -- tags made or deleted
