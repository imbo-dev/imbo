-- Links that let whoever has one into a group (DESIGN §25 migration 0025).
-- Only adds tables, so older builds keep working.

CREATE TABLE group_links (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    group_id    integer NOT NULL REFERENCES chat_groups (id) ON DELETE CASCADE,
    code        text NOT NULL UNIQUE,
    created_by  integer NOT NULL REFERENCES accounts (id),
    created_at  timestamptz NOT NULL DEFAULT now(),
    expires_at  timestamptz NOT NULL DEFAULT now() + interval '7 days',
    revoked_at  timestamptz
);
CREATE INDEX group_links_group ON group_links (group_id);

CREATE TABLE group_link_uses (
    link_id     bigint NOT NULL REFERENCES group_links (id) ON DELETE CASCADE,
    account_id  integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    joined_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (link_id, account_id)
);

-- Someone's links stop working when they leave the group or are removed.
CREATE FUNCTION imbo_group_left() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE group_links SET revoked_at = now()
    WHERE group_id = OLD.group_id AND created_by = OLD.account_id AND revoked_at IS NULL;
    RETURN NULL;
END $$;
CREATE TRIGGER group_members_left AFTER DELETE ON group_members
    FOR EACH ROW EXECUTE FUNCTION imbo_group_left();
