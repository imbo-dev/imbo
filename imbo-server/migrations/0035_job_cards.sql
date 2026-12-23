-- The card (FLOW-ASK) that a question of the tool itself is on, while it is
-- there: answering the card answers the question. Cards are deleted before
-- jobs are.
ALTER TABLE job_questions ADD COLUMN ask_id uuid REFERENCES asks (id) ON DELETE SET NULL;
CREATE INDEX job_questions_ask ON job_questions (ask_id) WHERE ask_id IS NOT NULL;
