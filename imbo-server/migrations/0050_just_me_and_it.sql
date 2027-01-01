-- The chat with an assistant can leave out what it and my sessions say to
-- each other (RULE-ASSISTANT-009). A column with a default: a build from
-- before runs on it as it is.
ALTER TABLE assistants ADD COLUMN hide_sessions boolean NOT NULL DEFAULT false;
