-- The desktop App signs in together with the computer it runs on: one
-- sign-in of each kind, tied by device_id, and ending one ends the other.

ALTER TABLE app_sessions DROP CONSTRAINT app_sessions_platform_check;
ALTER TABLE app_sessions ADD CONSTRAINT app_sessions_platform_check
    CHECK (platform IN ('ios', 'android', 'macos', 'windows', 'linux'));
ALTER TABLE app_sessions ADD COLUMN device_id uuid REFERENCES devices (id) ON DELETE CASCADE;
CREATE INDEX app_sessions_device ON app_sessions (device_id) WHERE device_id IS NOT NULL;

ALTER TABLE messages DROP CONSTRAINT messages_from_via_check;
ALTER TABLE messages ADD CONSTRAINT messages_from_via_check
    CHECK (from_via IN ('terminal', 'app', 'web', 'desktop'));
ALTER TABLE deliveries DROP CONSTRAINT deliveries_via_check;
ALTER TABLE deliveries ADD CONSTRAINT deliveries_via_check
    CHECK (via IN ('inject', 'prompt_hook', 'pull', 'web', 'app', 'desktop'));
