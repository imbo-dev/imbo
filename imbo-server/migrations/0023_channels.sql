-- Channels, topics and huddles (DESIGN §25 migration 0023).
--
-- A group's conversation from before stays what it was, `kind = 'group'`
-- with its `group_id`, and is now the group's main channel. The new kinds
-- leave `group_id` empty and say which group they are in with `in_group`:
-- a build from before 0023 finds a group's conversation by `group_id`, so
-- it still sees each group as one conversation and none of the rest, and
-- can be put back without touching the data. Everything else is new
-- columns, new tables and triggers.

CREATE TABLE channel_sections (
    id        bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    group_id  integer NOT NULL REFERENCES chat_groups (id) ON DELETE CASCADE,
    name      text NOT NULL,
    place     integer NOT NULL
);
CREATE INDEX channel_sections_group ON channel_sections (group_id);

ALTER TABLE conversations
    ADD COLUMN in_group     integer REFERENCES chat_groups (id),
    -- A channel's name, or the one the main channel was given.
    ADD COLUMN name         text,
    ADD COLUMN about        text,
    ADD COLUMN section_id   bigint REFERENCES channel_sections (id) ON DELETE SET NULL,
    ADD COLUMN place        integer NOT NULL DEFAULT 0,
    ADD COLUMN archived_at  timestamptz,
    -- A topic: the channel it hangs in and the message it was opened from.
    ADD COLUMN channel_id   bigint REFERENCES conversations (id) ON DELETE CASCADE,
    ADD COLUMN root_id      bigint UNIQUE REFERENCES messages (id) ON DELETE SET NULL,
    -- What a topic or a huddle is called. Taken from what someone wrote, so
    -- the server hands it out and never reads it.
    ADD COLUMN title        text,
    ADD COLUMN opened_by    integer REFERENCES accounts (id),
    ADD COLUMN closed_at    timestamptz,
    ADD COLUMN closed_by    integer REFERENCES accounts (id),
    -- The message in the channel that says what came of the topic.
    ADD COLUMN closing_id   bigint REFERENCES messages (id) ON DELETE SET NULL,
    -- The newest message, kept by the triggers below.
    ADD COLUMN last_id      bigint;

UPDATE conversations c SET in_group = c.group_id,
       last_id = (SELECT max(m.id) FROM messages m WHERE m.conversation_id = c.id);

-- A person's direct conversations from the other side; the unique one on
-- both accounts only finds them from the first.
CREATE INDEX conversations_account_hi ON conversations (account_hi) WHERE account_hi IS NOT NULL;
CREATE INDEX conversations_in_group ON conversations (in_group);
CREATE INDEX conversations_channel ON conversations (channel_id) WHERE channel_id IS NOT NULL;
CREATE INDEX conversations_closing ON conversations (closing_id) WHERE closing_id IS NOT NULL;
CREATE INDEX conversations_section ON conversations (section_id) WHERE section_id IS NOT NULL;

ALTER TABLE conversations DROP CONSTRAINT conversations_kind_check;
ALTER TABLE conversations DROP CONSTRAINT conversations_check;
ALTER TABLE conversations ADD CONSTRAINT conversations_check CHECK (
    CASE kind
        WHEN 'direct' THEN account_lo <= account_hi AND group_id IS NULL AND in_group IS NULL
        ELSE account_lo IS NULL AND account_hi IS NULL AND CASE kind
            WHEN 'group' THEN group_id IS NOT NULL AND in_group = group_id
            WHEN 'channel' THEN group_id IS NULL AND in_group IS NOT NULL AND name IS NOT NULL
            WHEN 'topic' THEN group_id IS NULL AND in_group IS NOT NULL AND channel_id IS NOT NULL
                              AND title IS NOT NULL
            WHEN 'temp' THEN group_id IS NULL AND in_group IS NULL AND title IS NOT NULL
            ELSE false END
    END
);

-- A group made by a build that doesn't know `in_group`.
CREATE FUNCTION imbo_conversation_group() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.in_group := NEW.group_id;
    RETURN NEW;
END $$;
CREATE TRIGGER conversations_group BEFORE INSERT ON conversations
    FOR EACH ROW WHEN (NEW.kind = 'group') EXECUTE FUNCTION imbo_conversation_group();

-- Who a topic or a huddle is among. A huddle is seen by these people only;
-- a topic by its whole group, and these are who it counts unread for.
-- Leaving the group takes the row with it.
CREATE TABLE channel_people (
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    account_id       integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    group_id         integer,
    joined_at        timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (conversation_id, account_id),
    FOREIGN KEY (group_id, account_id) REFERENCES group_members (group_id, account_id) ON DELETE CASCADE
);
CREATE INDEX channel_people_account ON channel_people (account_id);
CREATE INDEX channel_people_member ON channel_people (group_id, account_id);

-- The sessions that get a channel's, a topic's or a huddle's messages. The
-- main channel's are in member_sessions, as before.
CREATE TABLE channel_sessions (
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    agent_id         uuid NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    account_id       integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    group_id         integer,
    added_by         integer REFERENCES accounts (id),
    joined_at        timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (conversation_id, agent_id),
    FOREIGN KEY (group_id, account_id) REFERENCES group_members (group_id, account_id) ON DELETE CASCADE
);
CREATE INDEX channel_sessions_agent ON channel_sessions (agent_id);
CREATE INDEX channel_sessions_member ON channel_sessions (group_id, account_id);

CREATE VIEW conversation_sessions AS
    SELECT conversation_id, agent_id, account_id FROM channel_sessions
    UNION ALL
    SELECT c.id, s.agent_id, s.account_id
    FROM member_sessions s JOIN conversations c ON c.group_id = s.group_id;

-- Who a message names: a person, or a session (`agent_id`) and whose it is.
CREATE TABLE message_mentions (
    message_id       bigint NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    account_id       integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    agent_id         uuid REFERENCES agents (id) ON DELETE CASCADE,
    UNIQUE NULLS NOT DISTINCT (message_id, account_id, agent_id)
);
CREATE INDEX message_mentions_person ON message_mentions (account_id, conversation_id, message_id)
    WHERE agent_id IS NULL;
CREATE INDEX message_mentions_agent ON message_mentions (agent_id) WHERE agent_id IS NOT NULL;
CREATE INDEX message_mentions_conversation ON message_mentions (conversation_id);

-- The topic a message is the outcome of.
ALTER TABLE messages ADD COLUMN closes bigint REFERENCES conversations (id) ON DELETE SET NULL;
CREATE INDEX messages_closes ON messages (closes) WHERE closes IS NOT NULL;

-- What happened in a conversation, shown between its messages: who came,
-- who left, what was archived. Numbered with the messages, so the two sort
-- together, but kept apart from them: nothing that reads messages, a build
-- from before 0023 included, can take one for something said.
CREATE TABLE channel_events (
    id               bigint PRIMARY KEY DEFAULT nextval('messages_id_seq'),
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    kind             text NOT NULL,
    by_account       integer NOT NULL REFERENCES accounts (id),
    by_agent         uuid REFERENCES agents (id) ON DELETE SET NULL,
    accounts         integer[] NOT NULL DEFAULT '{}',
    agents           uuid[] NOT NULL DEFAULT '{}',
    created_at       timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX channel_events_conversation ON channel_events (conversation_id, id);
CREATE INDEX channel_events_by_agent ON channel_events (by_agent) WHERE by_agent IS NOT NULL;

INSERT INTO channel_events (conversation_id, kind, by_account)
SELECT c.id, 'migrated', g.created_by FROM conversations c JOIN chat_groups g ON g.id = c.group_id
WHERE g.dissolved_at IS NULL ORDER BY c.id;

-- What is unread is counted by who said it; with that in the index the
-- messages themselves need no look.
DROP INDEX messages_conversation_id;
CREATE INDEX messages_conversation_id ON messages (conversation_id, id) INCLUDE (from_account, from_agent_id);

-- A session's own messages, newest first.
CREATE INDEX messages_from_agent ON messages (from_agent_id, id) WHERE from_agent_id IS NOT NULL;

-- `all`, `mentions` or `none`; empty for the usual one of its kind. `muted`
-- stays the two-way switch the clients before had: on unless it is `all`.
ALTER TABLE conversation_prefs ADD COLUMN notify text CHECK (notify IN ('all', 'mentions', 'none'));

-- How a conversation rings for someone. A `notify` that `muted` disagrees
-- with was overtaken by a build that only writes `muted`.
CREATE FUNCTION imbo_notify_level(kind text, notify text, muted boolean) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN notify IS NOT NULL AND (notify <> 'all') = muted THEN notify
        WHEN muted THEN 'mentions'
        WHEN notify IS NULL AND kind = 'channel' THEN 'mentions'
        ELSE 'all' END;
$$;

-- A whole group silenced by one of its members, over its channels' own.
CREATE TABLE group_prefs (
    account_id  integer NOT NULL,
    group_id    integer NOT NULL,
    muted       boolean NOT NULL,
    PRIMARY KEY (account_id, group_id),
    FOREIGN KEY (group_id, account_id) REFERENCES group_members (group_id, account_id) ON DELETE CASCADE
);

-- The version of the interface each computer and App speaks: empty or 1
-- knows a group as one conversation, 2 knows channels.
ALTER TABLE devices ADD COLUMN api smallint;
ALTER TABLE app_sessions ADD COLUMN api smallint;

-- Whoever joins a group has read what was said before.
CREATE FUNCTION imbo_group_joined() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
    SELECT NEW.account_id, c.id, c.last_id FROM conversations c
    WHERE c.in_group = NEW.group_id AND c.last_id IS NOT NULL
    ON CONFLICT (account_id, conversation_id) DO UPDATE
        SET read_up_to = greatest(conversation_prefs.read_up_to, EXCLUDED.read_up_to);
    RETURN NULL;
END $$;
CREATE TRIGGER group_members_joined AFTER INSERT ON group_members
    FOR EACH ROW EXECUTE FUNCTION imbo_group_joined();

-- What was said before each member joined, which the clients before told
-- from what is unread by its time.
INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
SELECT m.account_id, c.id, b.last_id
FROM group_members m JOIN conversations c ON c.group_id = m.group_id
CROSS JOIN LATERAL (SELECT max(id) AS last_id FROM messages
                    WHERE conversation_id = c.id AND created_at < m.joined_at) b
WHERE b.last_id IS NOT NULL
ON CONFLICT (account_id, conversation_id) DO UPDATE
    SET read_up_to = EXCLUDED.read_up_to
    WHERE conversation_prefs.read_up_to < EXCLUDED.read_up_to;

-- Who sees a conversation.
CREATE FUNCTION imbo_readers(c conversations) RETURNS integer[]
LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN c.kind = 'direct' THEN ARRAY[c.account_lo, c.account_hi]
        WHEN c.kind = 'temp' THEN array(SELECT p.account_id FROM channel_people p WHERE p.conversation_id = c.id)
        ELSE imbo_group_members(c.in_group) END;
$$;

CREATE FUNCTION imbo_reads(c conversations, who integer) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN c.kind = 'direct' THEN who IN (c.account_lo, c.account_hi)
        WHEN c.kind = 'temp' THEN EXISTS (
            SELECT 1 FROM channel_people p WHERE p.conversation_id = c.id AND p.account_id = who)
        ELSE EXISTS (
            SELECT 1 FROM group_members m WHERE m.group_id = c.in_group AND m.account_id = who) END;
$$;

-- Live updates. A third part, '<account id>:<area>:<number>', is for
-- clients that know channels; the number is the conversation or, for
-- `channels`, the group, and 0 for neither. The two-part ones go on as
-- before for the others, and only about what those can see.
CREATE FUNCTION imbo_notify(accounts integer[], area text, about bigint) RETURNS void
LANGUAGE sql AS $$
    SELECT pg_notify('imbo_events', a || ':' || area || ':' || about) FROM unnest(accounts) AS a WHERE a IS NOT NULL;
$$;

CREATE OR REPLACE FUNCTION imbo_messages_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    c conversations;
    who integer[];
BEGIN
    UPDATE conversations SET last_id = greatest(last_id, NEW.id) WHERE id = NEW.conversation_id
    RETURNING * INTO c;
    who := imbo_readers(c);
    IF c.kind IN ('direct', 'group') THEN
        PERFORM imbo_notify(who, 'conversations');
    END IF;
    PERFORM imbo_notify(who, 'messages', c.id);
    RETURN NULL;
END $$;

-- An account deleted with what it said.
CREATE FUNCTION imbo_messages_gone() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE conversations c
    SET last_id = (SELECT max(m.id) FROM messages m WHERE m.conversation_id = c.id)
    WHERE c.id IN (SELECT conversation_id FROM gone) AND c.last_id IN (SELECT id FROM gone);
    RETURN NULL;
END $$;
CREATE TRIGGER messages_gone AFTER DELETE ON messages
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION imbo_messages_gone();

CREATE FUNCTION imbo_channel_events_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    c conversations;
BEGIN
    SELECT * INTO c FROM conversations WHERE id = NEW.conversation_id;
    PERFORM imbo_notify(imbo_readers(c), 'messages', c.id);
    RETURN NULL;
END $$;
CREATE TRIGGER channel_events_events AFTER INSERT ON channel_events
    FOR EACH ROW EXECUTE FUNCTION imbo_channel_events_changed();

-- A delivery that was made comes with its message; one that went through
-- changes the read mark, and in an inbox what is unread.
CREATE OR REPLACE FUNCTION imbo_deliveries_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    kind text;
    cv bigint;
    who integer[];
BEGIN
    SELECT ARRAY[NEW.account_id, m.from_account], c.kind, c.id INTO who, kind, cv
    FROM messages m JOIN conversations c ON c.id = m.conversation_id WHERE m.id = NEW.message_id;
    IF kind IN ('direct', 'group') THEN
        PERFORM imbo_notify(who, 'conversations');
    END IF;
    IF TG_OP = 'UPDATE' THEN
        PERFORM imbo_notify(who, 'receipts', cv);
        IF EXISTS (SELECT 1 FROM agents WHERE id = NEW.agent_id AND tool = 'terminal') THEN
            PERFORM imbo_notify(ARRAY[NEW.account_id], 'conversations', 0);
        END IF;
    END IF;
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION imbo_conversation_prefs_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r conversation_prefs := coalesce(NEW, OLD);
BEGIN
    IF EXISTS (SELECT 1 FROM conversations WHERE id = r.conversation_id AND kind IN ('direct', 'group')) THEN
        PERFORM imbo_notify(ARRAY[r.account_id], 'conversations');
    END IF;
    PERFORM imbo_notify(ARRAY[r.account_id], 'conversations', 0);
    RETURN NULL;
END $$;

CREATE FUNCTION imbo_group_prefs_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r group_prefs := coalesce(NEW, OLD);
BEGIN
    PERFORM imbo_notify(ARRAY[r.account_id], 'conversations');
    PERFORM imbo_notify(ARRAY[r.account_id], 'conversations', 0);
    RETURN NULL;
END $$;
CREATE TRIGGER group_prefs_events AFTER INSERT OR UPDATE OR DELETE ON group_prefs
    FOR EACH ROW EXECUTE FUNCTION imbo_group_prefs_changed();

CREATE OR REPLACE FUNCTION imbo_message_likes_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    c conversations;
    who integer[];
BEGIN
    SELECT cv.* INTO c FROM messages m JOIN conversations cv ON cv.id = m.conversation_id
    WHERE m.id = coalesce(NEW.message_id, OLD.message_id);
    who := imbo_readers(c);
    IF c.kind IN ('direct', 'group') THEN
        PERFORM imbo_notify(who, 'likes');
    END IF;
    PERFORM imbo_notify(who, 'likes', c.id);
    RETURN NULL;
END $$;

-- Members coming and going change what everyone's channels show, too.
CREATE OR REPLACE FUNCTION imbo_group_members_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r group_members := coalesce(NEW, OLD);
    who integer[] := imbo_group_members(r.group_id) || r.account_id;
BEGIN
    PERFORM imbo_notify(who, 'groups');
    PERFORM imbo_notify(who, 'conversations');
    PERFORM imbo_notify(who, 'channels', r.group_id);
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION imbo_member_sessions_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    gid integer := (coalesce(NEW, OLD)).group_id;
BEGIN
    PERFORM imbo_notify(imbo_group_members(gid), 'groups');
    PERFORM imbo_notify(imbo_group_members(gid), 'channels', gid);
    RETURN NULL;
END $$;

-- A channel, topic or huddle, its people and its sessions. `gone` is the
-- person a row was about, who may no longer be among the readers.
CREATE FUNCTION imbo_channel_changed(c conversations, gone integer) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF c.kind = 'temp' THEN
        PERFORM imbo_notify(imbo_readers(c) || gone, 'conversations', 0);
    ELSIF c.in_group IS NOT NULL THEN
        PERFORM imbo_notify(imbo_group_members(c.in_group) || gone, 'channels', c.in_group);
    END IF;
END $$;

CREATE FUNCTION imbo_conversations_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM imbo_channel_changed(NEW, NULL);
    IF TG_OP = 'UPDATE' AND OLD.kind = 'temp' AND NEW.kind <> 'temp' THEN
        PERFORM imbo_notify(imbo_group_members(NEW.in_group), 'conversations', 0);
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER conversations_events_insert AFTER INSERT ON conversations
    FOR EACH ROW WHEN (NEW.kind <> 'direct') EXECUTE FUNCTION imbo_conversations_changed();
CREATE TRIGGER conversations_events_update AFTER UPDATE ON conversations
    FOR EACH ROW
    WHEN (NEW.kind <> 'direct'
          AND (OLD.kind, OLD.in_group, OLD.name, OLD.about, OLD.section_id, OLD.place, OLD.archived_at,
               OLD.title, OLD.closed_at)
              IS DISTINCT FROM
              (NEW.kind, NEW.in_group, NEW.name, NEW.about, NEW.section_id, NEW.place, NEW.archived_at,
               NEW.title, NEW.closed_at))
    EXECUTE FUNCTION imbo_conversations_changed();

CREATE FUNCTION imbo_channel_members_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    c conversations;
    cv bigint;
    who integer;
BEGIN
    IF TG_OP = 'DELETE' THEN
        cv := OLD.conversation_id;
        who := OLD.account_id;
    ELSE
        cv := NEW.conversation_id;
        who := NEW.account_id;
    END IF;
    SELECT * INTO c FROM conversations WHERE id = cv;
    PERFORM imbo_channel_changed(c, who);
    RETURN NULL;
END $$;
CREATE TRIGGER channel_people_events AFTER INSERT OR DELETE ON channel_people
    FOR EACH ROW EXECUTE FUNCTION imbo_channel_members_changed();
CREATE TRIGGER channel_sessions_events AFTER INSERT OR DELETE ON channel_sessions
    FOR EACH ROW EXECUTE FUNCTION imbo_channel_members_changed();

CREATE FUNCTION imbo_channel_sections_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    gid integer := (coalesce(NEW, OLD)).group_id;
BEGIN
    PERFORM imbo_notify(imbo_group_members(gid), 'channels', gid);
    RETURN NULL;
END $$;
CREATE TRIGGER channel_sections_events AFTER INSERT OR UPDATE OR DELETE ON channel_sections
    FOR EACH ROW EXECUTE FUNCTION imbo_channel_sections_changed();
