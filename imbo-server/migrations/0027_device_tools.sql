-- The tools each computer has, as its daemon told them (DESIGN §25 migration
-- 0027). Only adds a column, so older builds keep working.
ALTER TABLE devices ADD COLUMN tools jsonb; -- NULL: it never said

-- The account's own list of computers changed. A connection that opens or
-- closes is told by the server itself.
CREATE FUNCTION imbo_devices_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM imbo_notify(ARRAY[NEW.account_id], 'devices');
    RETURN NULL;
END $$;
CREATE TRIGGER devices_added AFTER INSERT ON devices
    FOR EACH ROW EXECUTE FUNCTION imbo_devices_changed();
CREATE TRIGGER devices_changed AFTER UPDATE OF tools, revoked_at ON devices
    FOR EACH ROW
    WHEN (OLD.tools IS DISTINCT FROM NEW.tools OR OLD.revoked_at IS DISTINCT FROM NEW.revoked_at)
    EXECUTE FUNCTION imbo_devices_changed();
