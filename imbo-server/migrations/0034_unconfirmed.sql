-- The computer a message was sent from, on what went from one computer to a
-- session on another with a sign-in its owner never confirmed: a program
-- there may have written it.
ALTER TABLE messages ADD COLUMN from_device uuid;
