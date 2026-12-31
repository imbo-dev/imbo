-- Personal assistants that live in someone else's cloud: Dot in ChatGPT, Grok
-- Bot, Claude Duet (DESIGN §25 migration 0047). Each is a row of `agents`
-- without a computer that is never online, so an older server lists it
-- nowhere; what only an assistant has is here.

CREATE FUNCTION imbo_assistant(tool text) RETURNS boolean
    LANGUAGE sql IMMUTABLE PARALLEL SAFE
    RETURN tool IN ('dots', 'grok-bot', 'claude-duet');

CREATE TABLE assistants (
    id                uuid PRIMARY KEY REFERENCES agents (id) ON DELETE CASCADE,
    account_id        integer NOT NULL REFERENCES accounts (id),
    created_at        timestamptz NOT NULL DEFAULT now(),
    -- The steps of connecting it: the person set out to, it came to ask, they
    -- turned it away or let it in, and it showed that it hears of new
    -- messages. Only with the last one is it connected.
    asked_at          timestamptz,
    added_at          timestamptz,
    denied_at         timestamptz,
    allowed_at        timestamptz,
    ready_at          timestamptz,
    -- Why it isn't connected any more: `person`, who took back what they
    -- allowed, or `silent` when it stopped taking what it is told.
    gone              text CHECK (gone IN ('person', 'silent')),
    gone_at           timestamptz,
    -- It last read its messages.
    heard_at          timestamptz,
    -- Which of the owner's sessions it may write to, and whether they may
    -- write to it first.
    asks              text NOT NULL DEFAULT 'all' CHECK (asks IN ('all', 'some', 'none')),
    open_to_sessions  boolean NOT NULL DEFAULT false,
    -- Where it is told that something waits: a routine's webhook and its key.
    hook_url          text,
    hook_key          text,
    -- When it was last told, how often since it last read, and when to try
    -- again.
    woken_at          timestamptz,
    wakes             integer NOT NULL DEFAULT 0,
    wake_next         timestamptz,
    wake_error        text,
    CHECK ((hook_url IS NULL) = (hook_key IS NULL)),
    CHECK ((gone IS NULL) = (gone_at IS NULL))
);
CREATE INDEX assistants_account ON assistants (account_id);
CREATE INDEX assistants_wake ON assistants (wake_next) WHERE wake_next IS NOT NULL;

-- The sessions it may write to when that is `some`.
CREATE TABLE assistant_sessions (
    assistant_id  uuid NOT NULL REFERENCES assistants (id) ON DELETE CASCADE,
    agent_id      uuid NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    PRIMARY KEY (assistant_id, agent_id)
);

-- And the folders whose sessions it may write to, new ones too.
CREATE TABLE assistant_projects (
    assistant_id  uuid NOT NULL REFERENCES assistants (id) ON DELETE CASCADE,
    device_id     uuid NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    project_key   text NOT NULL,
    PRIMARY KEY (assistant_id, device_id, project_key)
);

-- Signing in to the MCP endpoint (OAuth 2.1). A client registers itself.
CREATE TABLE oauth_clients (
    id             text PRIMARY KEY,
    tool           text NOT NULL,
    name           text NOT NULL,
    redirect_uris  text[] NOT NULL,
    created_at     timestamptz NOT NULL DEFAULT now()
);

-- One request to be let in. It gets a code when the person allows it.
CREATE TABLE oauth_grants (
    id            uuid PRIMARY KEY,
    client_id     text NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
    redirect_uri  text NOT NULL,
    state         text,
    challenge     text NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    assistant_id  uuid REFERENCES assistants (id) ON DELETE CASCADE,
    code_hash     bytea UNIQUE,
    code_until    timestamptz
);
CREATE INDEX oauth_grants_client ON oauth_grants (client_id);

-- One row for each time it got or renewed its tokens. A refresh token that
-- was used stays good for a moment, in case the answer got lost.
CREATE TABLE oauth_tokens (
    id            uuid PRIMARY KEY,
    assistant_id  uuid NOT NULL REFERENCES assistants (id) ON DELETE CASCADE,
    client_id     text NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
    access_hash   bytea NOT NULL UNIQUE,
    access_until  timestamptz NOT NULL,
    refresh_hash  bytea NOT NULL UNIQUE,
    created_at    timestamptz NOT NULL DEFAULT now(),
    renewed_at    timestamptz
);
CREATE INDEX oauth_tokens_assistant ON oauth_tokens (assistant_id);
CREATE INDEX oauth_tokens_client ON oauth_tokens (client_id);

-- MCP Events: where it wants to hear of new messages.
CREATE TABLE assistant_subscriptions (
    id            text NOT NULL,
    assistant_id  uuid NOT NULL REFERENCES assistants (id) ON DELETE CASCADE,
    url           text NOT NULL,
    secret        bytea NOT NULL,
    until         timestamptz,
    created_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (assistant_id, id)
);

-- As in 0041; no contact ever sees an assistant, whatever they are shared.
CREATE OR REPLACE FUNCTION imbo_session_visible(owner integer, viewer integer, agent uuid, device uuid) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT 1 FROM contacts sc
        LEFT JOIN contact_shares cs ON cs.account_id = owner AND cs.peer_id = viewer
            AND (cs.agent_id = agent OR cs.device_id = device)
        WHERE sc.account_id = owner AND sc.peer_id = viewer AND sc.share <> 'none'
          AND NOT (device IS NULL AND EXISTS (SELECT 1 FROM assistants x WHERE x.id = agent))
          AND NOT EXISTS (SELECT 1 FROM blocks b WHERE b.account_id = owner AND b.blocked_id = viewer)
          AND (cs.agent_id = agent
               OR ((sc.share = 'all' OR cs.device_id = device
                    OR EXISTS (SELECT 1 FROM contact_projects p JOIN agents a ON a.id = agent
                               WHERE p.account_id = owner AND p.peer_id = viewer
                                 AND p.device_id = device AND p.project_key = a.project_key))
                   AND NOT EXISTS (SELECT 1 FROM job_sessions j WHERE j.agent_id = agent))));
$$;
