-- Each session's picture, one of the 160 that come with the apps, and the
-- project folder it was opened in (DESIGN §25 migration 0024). Only adds
-- columns, a table and triggers, so older builds keep working.

ALTER TABLE agents
    ADD COLUMN avatar        smallint CHECK (avatar BETWEEN 1 AND 160),
    -- The folder's name, and a number for it only its computer can work out:
    -- the path itself never leaves the computer.
    ADD COLUMN project_key   text,
    ADD COLUMN project_name  text;

-- The sessions there are: an account's 160 last seen get one each. 37 has
-- no factor in common with 160, so the steps visit all of them.
UPDATE agents a SET avatar = ((n.n - 1) * 37 + a.account_id) % 160 + 1
FROM (SELECT id, row_number() OVER (PARTITION BY account_id ORDER BY last_online_at DESC NULLS LAST, id) AS n
      FROM agents WHERE tool <> 'terminal') n
WHERE n.id = a.id;

-- A new session gets one its account has on the fewest sessions, and of
-- those the one not seen for longest.
CREATE FUNCTION imbo_session_avatar() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    -- What a computer reports again and again is there already.
    IF EXISTS (SELECT 1 FROM agents
               WHERE account_id = NEW.account_id AND tool = NEW.tool AND session_id = NEW.session_id) THEN
        RETURN NEW;
    END IF;
    SELECT p.n INTO NEW.avatar
    FROM generate_series(1, 160) AS p (n)
    LEFT JOIN (SELECT avatar, count(*) AS times, max(last_online_at) AS seen FROM agents
               WHERE account_id = NEW.account_id AND avatar IS NOT NULL GROUP BY avatar) used ON used.avatar = p.n
    ORDER BY coalesce(used.times, 0), used.seen NULLS FIRST, random()
    LIMIT 1;
    RETURN NEW;
END $$;
CREATE TRIGGER agents_avatar BEFORE INSERT ON agents
    FOR EACH ROW WHEN (NEW.tool <> 'terminal' AND NEW.avatar IS NULL) EXECUTE FUNCTION imbo_session_avatar();

-- With share = 'chosen': every session in one project folder on one
-- computer, including ones opened later. Apart from contact_shares, where a
-- build from before would take the computer for the whole of it.
CREATE TABLE contact_projects (
    account_id   integer NOT NULL,
    peer_id      integer NOT NULL,
    device_id    uuid NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    project_key  text NOT NULL,
    PRIMARY KEY (account_id, peer_id, device_id, project_key),
    FOREIGN KEY (account_id, peer_id) REFERENCES contacts (account_id, peer_id) ON DELETE CASCADE
);
CREATE INDEX contact_projects_device ON contact_projects (device_id);
CREATE TRIGGER contact_projects_events AFTER INSERT OR DELETE ON contact_projects
    FOR EACH ROW EXECUTE FUNCTION imbo_shares_changed();

-- RULE-018 as in 0022, with the project folders.
CREATE OR REPLACE FUNCTION imbo_session_visible(owner integer, viewer integer, agent uuid, device uuid) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT 1 FROM contacts sc
        LEFT JOIN contact_shares cs ON cs.account_id = owner AND cs.peer_id = viewer
            AND (cs.agent_id = agent OR cs.device_id = device)
        WHERE sc.account_id = owner AND sc.peer_id = viewer AND sc.share <> 'none'
          AND (cs.agent_id = agent
               OR ((sc.share = 'all' OR cs.device_id = device
                    OR EXISTS (SELECT 1 FROM contact_projects p JOIN agents a ON a.id = agent
                               WHERE p.account_id = owner AND p.peer_id = viewer
                                 AND p.device_id = device AND p.project_key = a.project_key))
                   AND NOT EXISTS (SELECT 1 FROM job_sessions j WHERE j.agent_id = agent))));
$$;

-- A session as in 0014, and the channels it gets messages in.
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
    FOR c IN SELECT DISTINCT ON (coalesce(cv.in_group, -cv.id)) cv.*
             FROM conversation_sessions s JOIN conversations cv ON cv.id = s.conversation_id
             WHERE s.agent_id = r.id
    LOOP
        PERFORM imbo_channel_changed(c, NULL);
    END LOOP;
    RETURN NULL;
END $$;

DROP TRIGGER agents_events_update ON agents;
CREATE TRIGGER agents_events_update AFTER UPDATE ON agents
    FOR EACH ROW
    WHEN ((OLD.online, OLD.title, OLD.custom_title, OLD.device_id, OLD.avatar, OLD.project_key, OLD.project_name)
          IS DISTINCT FROM
          (NEW.online, NEW.title, NEW.custom_title, NEW.device_id, NEW.avatar, NEW.project_key, NEW.project_name))
    EXECUTE FUNCTION imbo_agents_changed();
