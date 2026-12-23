-- A desktop sign-in asked for with the computer's own one: any program on
-- that computer can get one, so it doesn't stand for its owner.
ALTER TABLE app_sessions ADD COLUMN from_computer boolean NOT NULL DEFAULT false;

-- Sessions in the folder can stop asking first, and the owner said so with
-- their yes.
ALTER TABLE asks ADD COLUMN can_always boolean NOT NULL DEFAULT false;
ALTER TABLE asks ADD COLUMN always boolean NOT NULL DEFAULT false;
