-- The newest message of a session in one conversation: the list of my sessions
-- asks for 200 of them at once. By session alone it reads past everything the
-- session said elsewhere, by conversation alone past everything others said.
CREATE INDEX messages_from_agent_in ON messages (from_agent_id, conversation_id, id) WHERE from_agent_id IS NOT NULL;
DROP INDEX messages_to_agent;
CREATE INDEX messages_to_agent_in ON messages (to_agent_id, conversation_id, id) WHERE to_agent_id IS NOT NULL;
