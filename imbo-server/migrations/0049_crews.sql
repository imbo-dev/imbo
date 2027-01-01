-- Sessions a channel wakes only when it names them, sessions that may
-- manage channels, and a board in each channel. There are only columns with
-- a default and new tables: a build from before runs on it as it is.

ALTER TABLE member_sessions ADD COLUMN mentions_only boolean NOT NULL DEFAULT false;
ALTER TABLE channel_sessions ADD COLUMN mentions_only boolean NOT NULL DEFAULT false;

CREATE OR REPLACE VIEW conversation_sessions AS
    SELECT conversation_id, agent_id, account_id, mentions_only FROM channel_sessions
    UNION ALL
    SELECT c.id, s.agent_id, s.account_id, s.mentions_only
    FROM member_sessions s JOIN conversations c ON c.group_id = s.group_id;

CREATE TRIGGER member_sessions_wake AFTER UPDATE ON member_sessions
    FOR EACH ROW WHEN (OLD.mentions_only IS DISTINCT FROM NEW.mentions_only)
    EXECUTE FUNCTION imbo_member_sessions_changed();
CREATE TRIGGER channel_sessions_wake AFTER UPDATE ON channel_sessions
    FOR EACH ROW WHEN (OLD.mentions_only IS DISTINCT FROM NEW.mentions_only)
    EXECUTE FUNCTION imbo_channel_members_changed();

-- Its owner lets it make and change channels in their name.
ALTER TABLE agents ADD COLUMN manages boolean NOT NULL DEFAULT false;
CREATE TRIGGER agents_manages AFTER UPDATE ON agents
    FOR EACH ROW WHEN (OLD.manages IS DISTINCT FROM NEW.manages)
    EXECUTE FUNCTION imbo_agents_changed();

-- A channel's board: the highest version is the board, the ones below it
-- are what it said before.
CREATE TABLE board_versions (
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    version          integer NOT NULL,
    body             text NOT NULL,
    by_account       integer REFERENCES accounts (id) ON DELETE SET NULL,
    by_agent         uuid REFERENCES agents (id) ON DELETE SET NULL,
    created_at       timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (conversation_id, version)
);
CREATE INDEX board_versions_account ON board_versions (by_account);
CREATE INDEX board_versions_agent ON board_versions (by_agent);

-- The newest version a session has read, or was told of with a message.
CREATE TABLE board_told (
    agent_id         uuid NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    version          integer NOT NULL,
    PRIMARY KEY (agent_id, conversation_id)
);
CREATE INDEX board_told_conversation ON board_told (conversation_id);

CREATE FUNCTION imbo_board_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    c conversations;
BEGIN
    SELECT * INTO c FROM conversations WHERE id = NEW.conversation_id;
    PERFORM imbo_channel_changed(c, NULL);
    RETURN NULL;
END $$;
CREATE TRIGGER board_events AFTER INSERT ON board_versions
    FOR EACH ROW EXECUTE FUNCTION imbo_board_changed();
