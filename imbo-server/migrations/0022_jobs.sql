-- Jobs: work a program hands to one of its owner's computers, each in a new
-- session. programs, jobs, job_questions and job_calls hold what the server
-- works with; what a program, a session or the owner wrote is in
-- job_contents, which the server stores and hands out but never reads.
-- Only adds tables and leaves jobs' sessions out of what contacts see, so
-- older builds still run.

CREATE TABLE programs (
    id           uuid PRIMARY KEY,
    account_id   integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- The computer it was set up on; empty once that one is gone.
    device_id    uuid REFERENCES devices (id) ON DELETE SET NULL,
    tool         text NOT NULL,
    -- As its owner sees it; the computer keeps the real path itself.
    folder       text NOT NULL,
    name         text NOT NULL,
    avatar_id    uuid UNIQUE REFERENCES avatars (id) ON DELETE SET NULL,
    key_hash     bytea NOT NULL UNIQUE,
    key_hint     text NOT NULL,
    access       text NOT NULL DEFAULT 'ask_first' CHECK (access IN ('ask_first', 'full')),
    turned_on    boolean NOT NULL DEFAULT true,
    -- Set by its owner; empty for the server's number.
    per_day      integer,
    -- The only address results are sent to; empty when the program asks.
    callback     text,
    -- Signs what goes to `callback`.
    secret       bytea NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    revoked_at   timestamptz
);
CREATE INDEX programs_account ON programs (account_id);

-- Who changed what about a program, for its owner to look back on.
CREATE TABLE program_changes (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    program_id   uuid NOT NULL REFERENCES programs (id) ON DELETE CASCADE,
    at           timestamptz NOT NULL DEFAULT now(),
    what         text NOT NULL,
    -- What it was set to, for a name or a number.
    value        text,
    via          text NOT NULL
);
CREATE INDEX program_changes_program ON program_changes (program_id, id);

CREATE TABLE jobs (
    id           uuid PRIMARY KEY,
    program_id   uuid NOT NULL REFERENCES programs (id) ON DELETE CASCADE,
    account_id   integer NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- The session opened for it.
    agent_id     uuid REFERENCES agents (id) ON DELETE SET NULL,
    key          text NOT NULL,
    -- The program's access when it sent the job.
    access       text NOT NULL,
    state        text NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'working', 'waiting', 'done', 'failed', 'canceled', 'expired')),
    -- Counts up with every change its program or owner can see.
    rev          integer NOT NULL DEFAULT 1,
    error        text,
    rejections   integer NOT NULL DEFAULT 0,
    -- The computer has been offline while the job isn't over.
    offline      boolean NOT NULL,
    work_s       integer NOT NULL,
    -- Working time left, while the clock is stopped for the owner.
    left_s       integer,
    created_at   timestamptz NOT NULL DEFAULT now(),
    -- When the computer was told to open a session for it.
    sent_at      timestamptz,
    started_at   timestamptz,
    -- When it expires as things stand; empty once it is over.
    due_at       timestamptz,
    finished_at  timestamptz,
    UNIQUE (program_id, key)
);
CREATE INDEX jobs_open ON jobs (due_at) WHERE finished_at IS NULL;
CREATE INDEX jobs_account ON jobs (account_id, id);
CREATE INDEX jobs_agent ON jobs (agent_id) WHERE agent_id IS NOT NULL;

CREATE TABLE job_questions (
    job_id       uuid NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    n            integer NOT NULL,
    about        text NOT NULL
        CHECK (about IN ('send_out', 'delete', 'spend', 'production', 'other', 'computer')),
    asked_at     timestamptz NOT NULL DEFAULT now(),
    answered_at  timestamptz,
    allow        boolean,
    via          text,
    -- The answer reached the session.
    heard_at     timestamptz,
    PRIMARY KEY (job_id, n)
);

CREATE TABLE job_contents (
    job_id       uuid NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    -- task, input, schema, result, note or reason; question, command and
    -- answer with the number of the question.
    part         text NOT NULL,
    n            integer NOT NULL DEFAULT 0,
    -- JSON as it came.
    body         text NOT NULL,
    PRIMARY KEY (job_id, part, n)
);

-- What is sent to a program's callback address.
CREATE TABLE job_calls (
    id           uuid PRIMARY KEY,
    job_id       uuid NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    kind         text NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    attempts     integer NOT NULL DEFAULT 0,
    -- The next try; empty once delivered, given up or overtaken.
    next_at      timestamptz DEFAULT now(),
    sent_at      timestamptz,
    error        text
);
CREATE INDEX job_calls_job ON job_calls (job_id, id);
CREATE INDEX job_calls_due ON job_calls (next_at) WHERE next_at IS NOT NULL;

-- How many jobs a computer works on at once, when its owner set a number.
CREATE TABLE job_computers (
    device_id    uuid PRIMARY KEY REFERENCES devices (id) ON DELETE CASCADE,
    at_once      integer NOT NULL
);

-- Sessions opened for a job. Kept apart from jobs, whose records go sooner.
CREATE TABLE job_sessions (
    agent_id     uuid PRIMARY KEY REFERENCES agents (id) ON DELETE CASCADE
);

-- RULE-018 as in 0014, but a session opened for a job shows only to a
-- contact it wrote to (RULE-019), not to everyone who sees all of them.
CREATE OR REPLACE FUNCTION imbo_session_visible(owner integer, viewer integer, agent uuid, device uuid) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT 1 FROM contacts sc
        LEFT JOIN contact_shares cs ON cs.account_id = owner AND cs.peer_id = viewer
            AND (cs.agent_id = agent OR cs.device_id = device)
        WHERE sc.account_id = owner AND sc.peer_id = viewer AND sc.share <> 'none'
          AND (cs.agent_id = agent
               OR ((sc.share = 'all' OR cs.device_id = device)
                   AND NOT EXISTS (SELECT 1 FROM job_sessions j WHERE j.agent_id = agent))));
$$;
