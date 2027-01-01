-- Several Grok Bots share one connection (DESIGN §25 migration 0048). Only
-- adds columns that may be empty, so older builds still run.

-- Which of them said it, in its own words.
ALTER TABLE messages ADD COLUMN from_bot text;

ALTER TABLE assistants
    -- All that ever wrote, the first one first.
    ADD COLUMN bots text[] NOT NULL DEFAULT '{}',
    -- The one that last took what waited.
    ADD COLUMN taken_by text;
