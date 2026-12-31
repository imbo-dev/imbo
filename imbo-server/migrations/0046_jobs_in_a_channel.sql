-- Task sheets, and jobs a program hands to a channel (DESIGN §25 migration
-- 0046). Only adds columns that may be empty and indexes, so older builds
-- still run: to them a program's message is its owner's.

-- The program that said it, for its owner's account. A program that is gone
-- stays for as long as something it said does (jobs.cleanup).
ALTER TABLE messages ADD COLUMN from_program uuid REFERENCES programs (id) ON DELETE SET NULL;
CREATE INDEX messages_from_program ON messages (from_program) WHERE from_program IS NOT NULL;

ALTER TABLE jobs
    -- The name of the sheet it was started with.
    ADD COLUMN sheet text,
    -- What does it: the tool, the model and how hard it thinks.
    ADD COLUMN made_by jsonb,
    -- For a job given to a channel: where, and as which message, once its
    -- computer has vouched for the sheet. The number stays when the channel
    -- is gone: without one it would be a job for a session of its own.
    ADD COLUMN channel_id bigint,
    ADD COLUMN vouched_at timestamptz,
    ADD COLUMN message_id bigint UNIQUE REFERENCES messages (id) ON DELETE SET NULL,
    -- The topic the session that took it works in.
    ADD COLUMN topic_id bigint,
    -- Since when nobody has it, and when the channel was reminded of that.
    ADD COLUMN free_since timestamptz,
    ADD COLUMN nudged_at timestamptz,
    -- The channel knows how it ended.
    ADD COLUMN told boolean NOT NULL DEFAULT false;
CREATE INDEX jobs_channel ON jobs (channel_id) WHERE channel_id IS NOT NULL AND NOT told;
