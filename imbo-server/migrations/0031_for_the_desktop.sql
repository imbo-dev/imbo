-- What a computer runs, as it is shown: `macOS 26.2`.
ALTER TABLE devices ADD COLUMN os text;

-- The newest message a session got, for the list of sessions.
CREATE INDEX messages_to_agent ON messages (to_agent_id, id) WHERE to_agent_id IS NOT NULL;
