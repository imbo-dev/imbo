-- A passage quoted in a reply goes with the account that wrote it. Until now it
-- stayed in the row, unshown, once the message it is from was gone. Only
-- clears what nothing shows and adds an index, so older builds keep working.

-- Finds the replies to someone's messages as their account is deleted. Few
-- replies quote a passage, so it stays small.
CREATE INDEX messages_quote ON messages (quote) WHERE quote_text IS NOT NULL;

UPDATE messages r SET quote_text = NULL
WHERE r.quote_text IS NOT NULL AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.id = r.quote);
