-- Which news a person wants on their phone (FLOW-QUIET). No row: all of it.
CREATE TABLE alerts (
    account_id   integer PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
    ask          boolean NOT NULL DEFAULT true,
    reply        boolean NOT NULL DEFAULT true,
    mention      boolean NOT NULL DEFAULT true,
    direct       boolean NOT NULL DEFAULT true,
    request      boolean NOT NULL DEFAULT true,
    -- Phones stay quiet while the person is at a computer.
    here_first   boolean NOT NULL DEFAULT true,
    -- Between 23:00 and 8:00 only what waits for a yes or no makes a sound.
    quiet_night  boolean NOT NULL DEFAULT true
);

-- Where the phone is, by its IANA name. Empty: an App that doesn't say, whose
-- nights are like its days.
ALTER TABLE app_sessions ADD COLUMN tz text;
