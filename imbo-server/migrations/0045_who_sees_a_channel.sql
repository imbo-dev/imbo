-- Who can see a channel (DESIGN §25 migration 0045). A channel is either
-- for the whole group, as every channel was until now, or only for the
-- people its owner and admins picked; to everyone else it is not there.
--
-- A build from before 0045 does not know `limited` and shows such a channel
-- to the whole group, so once one is set this database cannot go back to
-- 2.0.0. Everything else here only adds a column, tables, functions and
-- triggers.

-- Only for the people in `channel_viewers`, the group's owner and its
-- admins. A topic carries what its channel has.
ALTER TABLE conversations ADD COLUMN limited boolean NOT NULL DEFAULT false;
ALTER TABLE conversations ADD CONSTRAINT conversations_limited
    CHECK (NOT limited OR kind IN ('channel', 'topic'));

-- Who was picked. The owner and the admins are not in it: they see every
-- channel by their role, and stay in it when they are no longer admins
-- only if they were picked as well. Leaving the group, or being removed
-- from it, takes the row with it.
CREATE TABLE channel_viewers (
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    account_id       integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    group_id         integer NOT NULL,
    added_by         integer REFERENCES accounts (id),
    added_at         timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (conversation_id, account_id),
    FOREIGN KEY (group_id, account_id) REFERENCES group_members (group_id, account_id) ON DELETE CASCADE
);
CREATE INDEX channel_viewers_account ON channel_viewers (account_id);
CREATE INDEX channel_viewers_member ON channel_viewers (group_id, account_id);

-- A channel someone was given or lost sight of, for those whose App or
-- desktop app keeps messages on the device: what it has of the conversation
-- from before `id` is no longer to be trusted. `id` is taken from the
-- messages' own numbers, as migration 0026 does, so a client goes by the
-- same mark for both. Only the newest of these for a conversation is kept:
-- it says everything the ones before it said.
CREATE TABLE channel_visibility (
    account_id       integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    id               bigint NOT NULL DEFAULT nextval('messages_id_seq'),
    conversation_id  bigint NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    -- They can see it now, so what was said before is to be fetched again;
    -- otherwise it goes and nothing takes its place.
    visible          boolean NOT NULL,
    created_at       timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (account_id, id)
);
CREATE INDEX channel_visibility_conversation ON channel_visibility (conversation_id);

-- Their devices are told at once, and their channels change with it: the
-- one they lost is gone from the list, the one they were given is in it.
CREATE FUNCTION imbo_visibility_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    gid integer;
BEGIN
    SELECT coalesce(up.in_group, c.in_group) INTO gid FROM conversations c
    LEFT JOIN conversations up ON up.id = c.channel_id WHERE c.id = NEW.conversation_id;
    PERFORM imbo_notify(ARRAY[NEW.account_id], 'messages', 0);
    PERFORM imbo_notify(ARRAY[NEW.account_id], 'channels', gid);
    RETURN NULL;
END $$;
CREATE TRIGGER channel_visibility_events AFTER INSERT ON channel_visibility
    FOR EACH ROW EXECUTE FUNCTION imbo_visibility_changed();

-- Writes down that `who` were given (`is_visible`) or lost sight of
-- conversation `cv`.
CREATE FUNCTION imbo_seen_changed(who integer[], cv bigint, is_visible boolean) RETURNS void
LANGUAGE sql AS $$
    WITH said AS (
        DELETE FROM channel_visibility WHERE conversation_id = cv AND account_id = ANY (who)
    )
    INSERT INTO channel_visibility (account_id, conversation_id, visible)
    SELECT a, cv, is_visible FROM unnest(who) AS a WHERE a IS NOT NULL;
$$;

-- A topic is seen by as many people as the channel it hangs in.
CREATE FUNCTION imbo_topic_limited() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.limited := coalesce((SELECT c.limited FROM conversations c WHERE c.id = NEW.channel_id), false);
    RETURN NEW;
END $$;
CREATE TRIGGER conversations_topic_limited BEFORE INSERT ON conversations
    FOR EACH ROW WHEN (NEW.kind = 'topic') EXECUTE FUNCTION imbo_topic_limited();

CREATE FUNCTION imbo_channel_limited() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE conversations SET limited = NEW.limited
    WHERE channel_id = NEW.id AND limited <> NEW.limited;
    RETURN NULL;
END $$;
CREATE TRIGGER conversations_limited AFTER UPDATE OF limited ON conversations
    FOR EACH ROW WHEN (NEW.kind = 'channel' AND OLD.limited IS DISTINCT FROM NEW.limited)
    EXECUTE FUNCTION imbo_channel_limited();

-- As in 0023, less those a limited channel was not given to. The viewers
-- are kept on the channel itself, so a topic asks its own.
CREATE OR REPLACE FUNCTION imbo_readers(c conversations) RETURNS integer[]
LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN c.kind = 'direct' THEN ARRAY[c.account_lo, c.account_hi]
        WHEN c.kind = 'temp' THEN array(SELECT p.account_id FROM channel_people p WHERE p.conversation_id = c.id)
        WHEN c.limited THEN array(
            SELECT m.account_id FROM group_members m
            WHERE m.group_id = c.in_group
              AND (m.role IN ('owner', 'admin')
                   OR EXISTS (SELECT 1 FROM channel_viewers v
                              WHERE v.conversation_id = coalesce(c.channel_id, c.id) AND v.account_id = m.account_id)))
        ELSE imbo_group_members(c.in_group) END;
$$;

CREATE OR REPLACE FUNCTION imbo_reads(c conversations, who integer) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN c.kind = 'direct' THEN who IN (c.account_lo, c.account_hi)
        WHEN c.kind = 'temp' THEN EXISTS (
            SELECT 1 FROM channel_people p WHERE p.conversation_id = c.id AND p.account_id = who)
        ELSE EXISTS (
            SELECT 1 FROM group_members m WHERE m.group_id = c.in_group AND m.account_id = who
              AND (NOT c.limited OR m.role IN ('owner', 'admin')
                   OR EXISTS (SELECT 1 FROM channel_viewers v
                              WHERE v.conversation_id = coalesce(c.channel_id, c.id) AND v.account_id = who))) END;
$$;

-- As in 0023, but a limited channel is only for those who see it.
CREATE OR REPLACE FUNCTION imbo_channel_changed(c conversations, gone integer) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF c.kind = 'temp' THEN
        PERFORM imbo_notify(imbo_readers(c) || gone, 'conversations', 0);
    ELSIF c.in_group IS NOT NULL THEN
        PERFORM imbo_notify(imbo_readers(c) || gone, 'channels', c.in_group);
    END IF;
END $$;

CREATE FUNCTION imbo_channel_viewers_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r channel_viewers := coalesce(NEW, OLD);
    c conversations;
BEGIN
    SELECT * INTO c FROM conversations WHERE id = r.conversation_id;
    PERFORM imbo_channel_changed(c, r.account_id);
    RETURN NULL;
END $$;
CREATE TRIGGER channel_viewers_events AFTER INSERT OR DELETE ON channel_viewers
    FOR EACH ROW EXECUTE FUNCTION imbo_channel_viewers_changed();

-- As in 0023, and a channel set to a few people changes what its group
-- shows as well.
DROP TRIGGER conversations_events_update ON conversations;
CREATE TRIGGER conversations_events_update AFTER UPDATE ON conversations
    FOR EACH ROW
    WHEN (NEW.kind <> 'direct'
          AND (OLD.kind, OLD.in_group, OLD.name, OLD.about, OLD.section_id, OLD.place, OLD.archived_at,
               OLD.title, OLD.closed_at, OLD.limited)
              IS DISTINCT FROM
              (NEW.kind, NEW.in_group, NEW.name, NEW.about, NEW.section_id, NEW.place, NEW.archived_at,
               NEW.title, NEW.closed_at, NEW.limited))
    EXECUTE FUNCTION imbo_conversations_changed();

-- As in 0023: whoever joins a group has read what was said before, in the
-- channels they can see. One they are given later is marked read then.
CREATE OR REPLACE FUNCTION imbo_group_joined() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
    SELECT NEW.account_id, c.id, c.last_id FROM conversations c
    WHERE c.in_group = NEW.group_id AND c.last_id IS NOT NULL AND NOT c.limited
    ON CONFLICT (account_id, conversation_id) DO UPDATE
        SET read_up_to = greatest(conversation_prefs.read_up_to, EXCLUDED.read_up_to);
    RETURN NULL;
END $$;

-- As in 0024, by channel and not by group: two channels of one group are
-- not seen by the same people any more.
CREATE OR REPLACE FUNCTION imbo_agents_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r agents := coalesce(NEW, OLD);
    c conversations;
BEGIN
    IF r.tool = 'terminal' THEN
        RETURN NULL;
    END IF;
    PERFORM imbo_notify(ARRAY[r.account_id], 'agents');
    PERFORM imbo_notify(array(
        SELECT account_id FROM contacts
        WHERE peer_id = r.account_id
          AND (imbo_session_visible(r.account_id, account_id, r.id, r.device_id)
               OR imbo_session_visible(r.account_id, account_id, r.id, OLD.device_id))), 'contacts');
    PERFORM imbo_notify(array(
        SELECT m.account_id FROM member_sessions s JOIN group_members m ON m.group_id = s.group_id
        WHERE s.agent_id = r.id), 'groups');
    FOR c IN SELECT cv.* FROM conversation_sessions s JOIN conversations cv ON cv.id = s.conversation_id
             WHERE s.agent_id = r.id
    LOOP
        PERFORM imbo_channel_changed(c, NULL);
    END LOOP;
    RETURN NULL;
END $$;

-- Where forwarded chat is from, for leaving out the name of a channel its
-- reader cannot see. Cards from before 0045 have none and are shown as they
-- were.
ALTER TABLE forwards ADD COLUMN conversation_id bigint REFERENCES conversations (id) ON DELETE SET NULL;

-- What happened in a conversation as 0023 keeps it, with what a change of
-- who can see it was: people `added` to the list or `dropped` from it, a
-- channel given to a few (`limited`) or to the whole group again
-- (`shared`). The kind of such an event is `pulled` when it gives sight of
-- it and `unseen` when it takes it away, so that a client from 2.0 fetches
-- a channel it is given from the start.
ALTER TABLE channel_events ADD COLUMN seen text
    CHECK (seen IN ('added', 'dropped', 'limited', 'shared'));
