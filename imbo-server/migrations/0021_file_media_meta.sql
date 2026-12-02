-- What the web app and the App need to lay a picture or a video out before
-- they download it (DESIGN ENT-File, ADR-077, §25 migration 0021): a
-- picture's size as the server read it from the file's header, and the size
-- of the cover picture uploaded for a video (API-094). Files already here
-- keep all four empty. Adds columns only; older builds keep working.

ALTER TABLE files
    ADD COLUMN width        integer,
    ADD COLUMN height       integer,
    ADD COLUMN cover_width  integer,
    ADD COLUMN cover_height integer;
