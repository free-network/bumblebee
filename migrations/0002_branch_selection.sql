-- Which branches a mirror syncs: 'all', 'primary' (the default branch), or 'list' (branch_list).
ALTER TABLE mirrors ADD COLUMN branches TEXT NOT NULL DEFAULT 'all' CHECK (branches IN ('all', 'primary', 'list'));
-- Comma-separated branch names, for branches = 'list'.
ALTER TABLE mirrors ADD COLUMN branch_list TEXT;
