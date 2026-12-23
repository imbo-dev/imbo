-- What a session waits for its owner to allow (FLOW-ASK). The server works
-- with who asked, when, and how it ended; what it wants to do is in
-- content, which the server stores and hands out but never reads.
CREATE TABLE asks (
    -- Made up by the computer.
    id           uuid PRIMARY KEY,
    account_id   integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    device_id    uuid NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    agent_id     uuid NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    about        text NOT NULL CHECK (about IN ('command', 'edit', 'other')),
    content      text NOT NULL,
    -- content is only the start of it, so a yes is given at the terminal.
    partial      boolean NOT NULL,
    asked_at     timestamptz NOT NULL DEFAULT now(),
    answered_at  timestamptz,
    allow        boolean,
    via          text,
    -- The answer reached the tool.
    heard_at     timestamptz,
    -- The tool stopped waiting and nobody had answered.
    ended_at     timestamptz,
    -- Phones were told.
    rung         boolean NOT NULL DEFAULT false
);
CREATE INDEX asks_account ON asks (account_id, asked_at);
CREATE INDEX asks_open ON asks (device_id) WHERE heard_at IS NULL AND ended_at IS NULL;
