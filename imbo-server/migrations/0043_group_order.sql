-- Each member's own order of their groups (RULE-GROUP-ORDER-001). Only adds a
-- column and replaces a trigger's function, so older builds keep working.

-- Where the group goes in the member's list; without one, after those with
-- one, by name.
ALTER TABLE group_members ADD COLUMN place integer;

-- As in 0041, but a member putting their groups in order is told to their own
-- devices alone.
CREATE OR REPLACE FUNCTION imbo_group_members_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    r group_members := coalesce(NEW, OLD);
    who integer[];
BEGIN
    IF TG_OP = 'UPDATE' AND NEW.place IS DISTINCT FROM OLD.place AND NEW.role = OLD.role THEN
        PERFORM imbo_notify(ARRAY[r.account_id], 'groups');
        RETURN NULL;
    END IF;
    who := imbo_group_members(r.group_id) || r.account_id;
    PERFORM imbo_notify(who, 'groups');
    PERFORM imbo_notify(who, 'conversations');
    PERFORM imbo_notify(who, 'channels', r.group_id);
    IF TG_OP = 'UPDATE' AND NEW.role IS DISTINCT FROM OLD.role THEN
        PERFORM imbo_notify(ARRAY[r.account_id], 'requests');
    END IF;
    RETURN NULL;
END $$;
