-- Being removed from a group or having it dissolved shows in the direct
-- conversation with whoever did it as something that happened; someone I
-- block sees none of my sessions; and my own devices hear of my new name.
-- Only adds a column, functions and a trigger, so older builds keep working.

-- What happened, as clients are told it, with people by number alone; `body`
-- keeps the words for clients from before (ADR-028).
ALTER TABLE messages ADD COLUMN event jsonb;

-- The ones sent before: only where the whole of it is what the server says,
-- of a group there is or was.
UPDATE messages m
SET event = jsonb_build_object('kind', CASE WHEN t.removed IS NULL THEN 'dissolved' ELSE 'removed' END,
                               'group', jsonb_build_object('id', g.id, 'name', coalesce(t.removed[1], t.dissolved[1])))
    || CASE WHEN t.removed IS NULL THEN '{}'
            ELSE jsonb_build_object('accounts', jsonb_build_array(
                     jsonb_build_object('account', c.account_lo + c.account_hi - m.from_account))) END
    || CASE WHEN t.dissolved[3] LIKE 'because %' THEN '{}'
            ELSE jsonb_build_object('by', jsonb_build_object('account', m.from_account)) END
FROM (SELECT id, conversation_id,
             regexp_match(body, '^You were removed from group (.*) \(#(\d{1,9})\) by .*\.$') AS removed,
             regexp_match(body, '^Group (.*) \(#(\d{1,9})\) was dissolved (by .*|because its owner deleted their account|because its owner''s account was deleted)\.$') AS dissolved
      FROM messages WHERE client_msg_id LIKE 'group-notice-%') t
JOIN conversations c ON c.id = t.conversation_id AND c.kind = 'direct'
JOIN chat_groups g ON g.id = coalesce(t.removed[2], t.dissolved[2])::integer
WHERE m.id = t.id;

CREATE INDEX messages_event ON messages (from_account, id) WHERE event IS NOT NULL;

-- RULE-018 as in 0024, and nothing for someone the owner blocks (RULE-013):
-- what they had set stays for when they unblock them.
CREATE OR REPLACE FUNCTION imbo_session_visible(owner integer, viewer integer, agent uuid, device uuid) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT 1 FROM contacts sc
        LEFT JOIN contact_shares cs ON cs.account_id = owner AND cs.peer_id = viewer
            AND (cs.agent_id = agent OR cs.device_id = device)
        WHERE sc.account_id = owner AND sc.peer_id = viewer AND sc.share <> 'none'
          AND NOT EXISTS (SELECT 1 FROM blocks b WHERE b.account_id = owner AND b.blocked_id = viewer)
          AND (cs.agent_id = agent
               OR ((sc.share = 'all' OR cs.device_id = device
                    OR EXISTS (SELECT 1 FROM contact_projects p JOIN agents a ON a.id = agent
                               WHERE p.account_id = owner AND p.peer_id = viewer
                                 AND p.device_id = device AND p.project_key = a.project_key))
                   AND NOT EXISTS (SELECT 1 FROM job_sessions j WHERE j.agent_id = agent))));
$$;

-- A block or its end: my contact list, and theirs when I am in it.
CREATE FUNCTION imbo_blocks_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r blocks := coalesce(NEW, OLD);
BEGIN
    PERFORM imbo_notify(ARRAY[r.account_id] || array(
        SELECT account_id FROM contacts WHERE account_id = r.blocked_id AND peer_id = r.account_id), 'contacts');
    RETURN NULL;
END $$;
CREATE TRIGGER blocks_events AFTER INSERT OR DELETE ON blocks
    FOR EACH ROW EXECUTE FUNCTION imbo_blocks_changed();

-- As in 0023, and when a member's role changes, the join requests they
-- handle change with it (API-038, API-089, API-090).
CREATE OR REPLACE FUNCTION imbo_group_members_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r group_members := coalesce(NEW, OLD);
    who integer[] := imbo_group_members(r.group_id) || r.account_id;
BEGIN
    PERFORM imbo_notify(who, 'groups');
    PERFORM imbo_notify(who, 'conversations');
    PERFORM imbo_notify(who, 'channels', r.group_id);
    IF TG_OP = 'UPDATE' AND NEW.role IS DISTINCT FROM OLD.role THEN
        PERFORM imbo_notify(ARRAY[r.account_id], 'requests');
    END IF;
    RETURN NULL;
END $$;

-- As in 0013, and the account's own other devices.
CREATE OR REPLACE FUNCTION imbo_accounts_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    peers integer[] := array(SELECT account_id FROM contacts WHERE peer_id = NEW.id);
    mates integer[] := array(
        SELECT DISTINCT o.account_id FROM group_members m JOIN group_members o ON o.group_id = m.group_id
        WHERE m.account_id = NEW.id AND o.account_id <> NEW.id);
BEGIN
    PERFORM imbo_notify(peers || NEW.id, 'contacts');
    PERFORM imbo_notify(mates, 'groups');
    PERFORM imbo_notify(peers || mates, 'conversations');
    RETURN NULL;
END $$;
