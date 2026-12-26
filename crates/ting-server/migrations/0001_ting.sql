-- Everything Ting stores. Runs once, with `ting-server migrate`, never when a copy starts.
--
-- Text is COLLATE "C": ids and times compare byte by byte, exactly as they did in SQLite, whatever
-- language the database is set to. `created` is RFC 3339 in UTC with microseconds, so it sorts as text.

-- The type catalogue ------------------------------------------------------------------------------
CREATE TABLE types(
    ctx text COLLATE "C" NOT NULL,
    app text COLLATE "C" NOT NULL,
    name text COLLATE "C" NOT NULL,
    description text NOT NULL,
    PRIMARY KEY(ctx, name)
);
CREATE INDEX types_app ON types(ctx, app, name);
CREATE TABLE type_schemas(
    ctx text COLLATE "C" NOT NULL,
    name text COLLATE "C" NOT NULL,
    schema text NOT NULL,
    PRIMARY KEY(ctx, name)
);
CREATE TABLE type_namespaces(
    ctx text COLLATE "C" NOT NULL,
    prefix text COLLATE "C" NOT NULL,
    owner_app text COLLATE "C" NOT NULL,
    PRIMARY KEY(ctx, prefix)
);

-- What each recipient allowed ---------------------------------------------------------------------
CREATE TABLE grants(
    id text COLLATE "C" PRIMARY KEY,
    ctx text COLLATE "C" NOT NULL,
    app text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    active boolean NOT NULL,
    off_by_recipient boolean NOT NULL DEFAULT false, -- then only they can switch it on again, not the app
    UNIQUE(ctx, app, recipient)
);
CREATE INDEX grants_recipient ON grants(ctx, recipient);
-- Only the scope 'delivery:required' is still used; older scopes are kept as they were.
CREATE TABLE preferences(
    ctx text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    app text COLLATE "C" NOT NULL,
    scope text COLLATE "C" NOT NULL,
    enabled boolean NOT NULL,
    PRIMARY KEY(ctx, recipient, app, scope)
);
CREATE TABLE ting_preferences(
    ctx text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    app text COLLATE "C" NOT NULL,
    scope text COLLATE "C" NOT NULL,
    mode text COLLATE "C" NOT NULL,
    PRIMARY KEY(ctx, recipient, app, scope)
);
CREATE TABLE silent_schedules(
    ctx text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    time text COLLATE "C" NOT NULL DEFAULT '09:00',
    timezone text COLLATE "C" NOT NULL DEFAULT 'UTC',
    next_at bigint NOT NULL,
    default_pending boolean NOT NULL DEFAULT false,
    PRIMARY KEY(ctx, recipient)
);
CREATE INDEX silent_schedules_due ON silent_schedules(next_at) WHERE enabled;

-- One row per recipient. Whoever changes anything about a recipient's tings locks this row first, so
-- all copies take turns for the same recipient and never wait for different ones. `last_created` makes
-- each ting later than the one before it, even if the clock jumps back.
CREATE TABLE recipients(
    ctx text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    last_created timestamptz NOT NULL DEFAULT '-infinity',
    PRIMARY KEY(ctx, recipient)
);

-- Tings and their way to the receivers ------------------------------------------------------------
CREATE TABLE tings(
    id text COLLATE "C" PRIMARY KEY,
    ctx text COLLATE "C" NOT NULL,
    app text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    type text COLLATE "C" NOT NULL,
    created text COLLATE "C" NOT NULL,
    body text NOT NULL,                      -- the exact JSON as it was accepted; never rewritten
    silent boolean NOT NULL,
    read boolean NOT NULL DEFAULT false,
    session_id text COLLATE "C"              -- a copy of body.session_id, because SQL must not parse body
);
CREATE INDEX tings_inbox ON tings(ctx, recipient, created DESC, id DESC);
CREATE INDEX tings_sent ON tings(ctx, app, created DESC, id DESC);
CREATE INDEX tings_age ON tings(created);
CREATE TABLE silent_state(
    message text COLLATE "C" PRIMARY KEY REFERENCES tings(id) ON DELETE CASCADE,
    sent boolean NOT NULL DEFAULT false
);
CREATE INDEX silent_state_waiting ON silent_state(message) WHERE NOT sent;
CREATE TABLE keys(
    ctx text COLLATE "C" NOT NULL,
    owner text COLLATE "C" NOT NULL,
    kind text COLLATE "C" NOT NULL,
    key text COLLATE "C" NOT NULL,
    fingerprint text NOT NULL,
    response text NOT NULL,
    expires bigint NOT NULL,
    PRIMARY KEY(ctx, owner, kind, key)
);
CREATE INDEX keys_expires ON keys(expires);
CREATE TABLE hooks(
    id text COLLATE "C" PRIMARY KEY,
    ctx text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    state text COLLATE "C" NOT NULL,         -- connected, disconnected, paused or detached
    receiver text COLLATE "C",
    session text COLLATE "C"
);
CREATE INDEX hooks_owner ON hooks(ctx, recipient);
CREATE INDEX hooks_receiver ON hooks(receiver) WHERE receiver IS NOT NULL;
CREATE TABLE deliveries(
    hook text COLLATE "C" NOT NULL REFERENCES hooks(id),
    message text COLLATE "C" NOT NULL REFERENCES tings(id),
    offered boolean NOT NULL DEFAULT false,
    offer_receiver text COLLATE "C",
    delivery boolean NOT NULL DEFAULT false,
    read boolean NOT NULL DEFAULT false,
    last_offer bigint NOT NULL DEFAULT 0,
    digest boolean NOT NULL DEFAULT false,
    PRIMARY KEY(hook, message)
);
CREATE INDEX deliveries_message ON deliveries(message);
CREATE INDEX deliveries_open ON deliveries(hook) WHERE NOT read;

-- Live connections --------------------------------------------------------------------------------
-- A running copy of the server renews `seen` every few seconds. When it stops doing that, another
-- copy frees its receivers.
CREATE TABLE copies(
    id text COLLATE "C" PRIMARY KEY,
    seen timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE receiver_sessions(
    id text COLLATE "C" PRIMARY KEY,
    created text COLLATE "C" NOT NULL,
    copy text COLLATE "C" NOT NULL           -- the copy that holds the connection
);
CREATE INDEX receiver_sessions_copy ON receiver_sessions(copy);
CREATE TABLE receiver_accounts(
    receiver text COLLATE "C" NOT NULL REFERENCES receiver_sessions(id) ON DELETE CASCADE,
    ctx text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    auth_session text COLLATE "C" NOT NULL,
    PRIMARY KEY(receiver, ctx, recipient)
);
CREATE INDEX receiver_accounts_owner ON receiver_accounts(ctx, recipient);
CREATE INDEX receiver_accounts_session ON receiver_accounts(auth_session);
CREATE TABLE session_deliveries(
    receiver text COLLATE "C" NOT NULL REFERENCES receiver_sessions(id) ON DELETE CASCADE,
    message text COLLATE "C" NOT NULL REFERENCES tings(id) ON DELETE CASCADE,
    batch text COLLATE "C",
    PRIMARY KEY(receiver, message)
);
CREATE INDEX session_deliveries_message ON session_deliveries(message);
-- Messages to a connection that must not get lost, such as "paused". They are stored in the same
-- transaction as the change that caused them, and the copy with the connection sends them in order.
CREATE TABLE receiver_events(
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    receiver text COLLATE "C" NOT NULL REFERENCES receiver_sessions(id) ON DELETE CASCADE,
    value text NOT NULL
);
CREATE INDEX receiver_events_receiver ON receiver_events(receiver, id);

-- Lists and sign-in -------------------------------------------------------------------------------
CREATE TABLE cursors(
    id text COLLATE "C" PRIMARY KEY,
    binding text NOT NULL,
    position text NOT NULL,
    boundary text NOT NULL,
    expires bigint NOT NULL
);
CREATE INDEX cursors_expires ON cursors(expires);
CREATE TABLE login_attempts(
    id text COLLATE "C" PRIMARY KEY,
    next text NOT NULL,
    expires bigint NOT NULL
);
CREATE INDEX login_attempts_expires ON login_attempts(expires);
-- `payload` and `response` are encrypted with TING_ENCRYPTION_KEY and bound to their id.
CREATE TABLE account_sessions(
    id text COLLATE "C" PRIMARY KEY,
    payload bytea NOT NULL,
    revoked boolean NOT NULL DEFAULT false,
    revoke_pending boolean NOT NULL DEFAULT false,
    accounts text COLLATE "C" NOT NULL,      -- the Accounts that issued this sign-in
    revoke_after bigint NOT NULL DEFAULT 0   -- a copy that retries a sign-out moves this ahead first
);
CREATE INDEX account_sessions_revoking ON account_sessions(revoke_after) WHERE revoke_pending;
CREATE TABLE account_logins(
    id text COLLATE "C" PRIMARY KEY,
    credential_hash text COLLATE "C" NOT NULL UNIQUE,
    response bytea NOT NULL,
    session text COLLATE "C" NOT NULL
);
CREATE TABLE account_exchanges(
    id text COLLATE "C" PRIMARY KEY,
    credential_hash text COLLATE "C" NOT NULL UNIQUE
);

-- Kept from the time before Silicon Accounts: one JSON object per old row. The server never reads it.
CREATE TABLE legacy_rows(
    source text COLLATE "C" NOT NULL,        -- the old table's name
    number bigint NOT NULL,                  -- its row number there
    value text NOT NULL,
    PRIMARY KEY(source, number)
);
-- One row per finished `ting-move-data`, with the counts and checksums it compared.
CREATE TABLE data_moves(
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    finished timestamptz NOT NULL DEFAULT now(),
    summary text NOT NULL
);
