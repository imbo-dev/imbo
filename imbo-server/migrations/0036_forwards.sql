-- A piece of chat someone forwarded (FLOW-FORWARD): the messages they
-- picked in one conversation, copied once, for every message that carries
-- it. What it is from and who said what are numbers for the server alone;
-- whoever gets it is told names, so nothing in it leads back. `title` and
-- `body` are what people wrote: stored and handed out, never read.
CREATE TABLE forwards (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    account_id   integer NOT NULL REFERENCES accounts (id),
    created_at   timestamptz NOT NULL DEFAULT now(),
    kind         text NOT NULL CHECK (kind IN ('channel', 'topic', 'temp', 'direct', 'session')),
    group_name   text,
    -- Null for a main channel nobody renamed.
    channel_name text,
    title        text,
    -- Whose words the title is.
    opened_by    integer,
    -- The two of a direct conversation, or the one whose sessions these are.
    people       integer[] NOT NULL DEFAULT '{}',
    sessions     text[] NOT NULL DEFAULT '{}'
);
CREATE INDEX forwards_account ON forwards (account_id);

CREATE TABLE forward_items (
    forward_id     bigint NOT NULL REFERENCES forwards (id) ON DELETE CASCADE,
    -- From 1, in the order they were said.
    n              smallint NOT NULL,
    from_account   integer NOT NULL REFERENCES accounts (id),
    -- As the session was called then; null when the person said it.
    session_title  text,
    session_avatar smallint,
    session_tool   text,
    -- Null once whoever said it deleted their account.
    body           text,
    -- The forward this message carried itself.
    inner_id       bigint REFERENCES forwards (id),
    said_at        timestamptz NOT NULL,
    PRIMARY KEY (forward_id, n)
);
CREATE INDEX forward_items_from ON forward_items (from_account);
CREATE INDEX forward_items_inner ON forward_items (inner_id) WHERE inner_id IS NOT NULL;

-- The files stay the ones sent with the messages picked.
CREATE TABLE forward_files (
    file_id    uuid NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    forward_id bigint NOT NULL,
    n          smallint NOT NULL,
    PRIMARY KEY (file_id, forward_id),
    FOREIGN KEY (forward_id, n) REFERENCES forward_items (forward_id, n) ON DELETE CASCADE
);
CREATE INDEX forward_files_item ON forward_files (forward_id, n);

ALTER TABLE messages ADD COLUMN forward_id bigint REFERENCES forwards (id);
CREATE INDEX messages_forward ON messages (forward_id) WHERE forward_id IS NOT NULL;
