-- What an assistant opens a file by, or puts one up by, without signing in
-- (RULE-ASSISTANT-010). Only the hash of it is kept.
CREATE TABLE file_links (
    hash          bytea PRIMARY KEY CHECK (length(hash) = 32),
    assistant_id  uuid NOT NULL REFERENCES assistants (id) ON DELETE CASCADE,
    -- Of a file that is there to be read, or the one it will be once it is
    -- put up; then `name` is what it is to be called.
    file_id       uuid NOT NULL,
    name          text,
    until         timestamptz NOT NULL
);
CREATE INDEX file_links_until ON file_links (until);
CREATE INDEX file_links_put_up ON file_links (assistant_id, file_id) WHERE name IS NOT NULL;
