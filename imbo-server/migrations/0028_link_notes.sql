-- What whoever made a group link says to those who open it (DESIGN §25
-- migration 0028). Only adds a column, so older builds keep working.
ALTER TABLE group_links ADD COLUMN note text;
