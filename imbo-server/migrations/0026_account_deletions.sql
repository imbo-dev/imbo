-- Accounts deleted, for those whose App or desktop app keeps messages on
-- the device (DESIGN §25 migration 0026). What the account said is gone
-- from here; they still have it, and may be offline just then, so each has
-- a row to find when it next asks what is new. `id` is taken from the
-- messages' own numbers: everything the account said comes before it, and a
-- client goes by the same mark for both. Only adds a table: a build from
-- before 0026 deletes accounts without telling anyone, as it did.

CREATE TABLE account_deletions (
    account_id  integer NOT NULL REFERENCES accounts (id),
    id          bigint NOT NULL,
    deleted_id  integer NOT NULL REFERENCES deleted_accounts (id),
    created_at  timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (account_id, id)
);

CREATE FUNCTION imbo_account_deleted() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM imbo_notify(ARRAY[NEW.account_id], 'messages', 0);
    RETURN NULL;
END $$;
CREATE TRIGGER account_deletions_events AFTER INSERT ON account_deletions
    FOR EACH ROW EXECUTE FUNCTION imbo_account_deleted();
