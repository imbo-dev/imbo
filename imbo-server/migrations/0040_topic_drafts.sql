-- What came of a topic, drafted on one of my computers with the tool and the
-- sign-in of a session of mine in it, for me to change and post myself
-- (FLOW-DRAFT). The server works with who asked, when, and how it ended; body
-- and detail it stores and hands out but never reads.
CREATE TABLE topic_drafts (
    id              uuid PRIMARY KEY,
    conversation_id bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    -- Who asked, and the only one who sees it.
    account_id      integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- Whose tool and sign-in write it, and where.
    agent_id        uuid NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    device_id       uuid NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    client_msg_id   text NOT NULL,
    asked_at        timestamptz NOT NULL DEFAULT now(),
    -- Null while it is being written.
    ended_at        timestamptz,
    -- Why there is none.
    reason          text CHECK (reason IN ('lost', 'slow', 'quota', 'signed_out', 'plan', 'other')),
    detail          text,
    -- The newest message it is from, how many it is from, and how many older
    -- ones didn't fit.
    up_to           bigint,
    read            integer,
    left_out        integer,
    body            text,
    UNIQUE (conversation_id, account_id),
    CHECK ((ended_at IS NOT NULL) = (body IS NOT NULL OR reason IS NOT NULL))
);
CREATE INDEX topic_drafts_writing ON topic_drafts (device_id) WHERE ended_at IS NULL;
CREATE INDEX topic_drafts_agent ON topic_drafts (agent_id);
