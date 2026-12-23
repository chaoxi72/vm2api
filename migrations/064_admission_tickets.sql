-- Durable front-door admission tickets.  The scheduler owns the fairness policy, while this
-- table makes a submitted turn observable and recoverable across gateway restarts.
CREATE TABLE admission_tickets (
    id text PRIMARY KEY,
    user_id text NOT NULL,
    api_key_id text NOT NULL,
    task_id text NOT NULL,
    session_id text,
    pool_id text,
    account_id text,
    state text NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'admitted', 'claimed', 'cancelled', 'expired')),
    priority integer NOT NULL DEFAULT 0,
    estimated_tokens bigint NOT NULL DEFAULT 0 CHECK (estimated_tokens >= 0),
    payload_json text,
    created_at_ms bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    expires_at_ms bigint NOT NULL,
    admitted_at_ms bigint,
    claimed_at_ms bigint,
    cancelled_at_ms bigint,
    lease_owner text,
    lease_expires_at_ms bigint,
    last_error text,
    CHECK (expires_at_ms >= created_at_ms)
);

CREATE INDEX admission_tickets_pending_order
    ON admission_tickets (pool_id, priority DESC, created_at_ms, id)
    WHERE state = 'pending';
CREATE INDEX admission_tickets_user_state
    ON admission_tickets (user_id, state, created_at_ms);
CREATE INDEX admission_tickets_expiry
    ON admission_tickets (expires_at_ms)
    WHERE state IN ('pending', 'admitted');
CREATE UNIQUE INDEX admission_tickets_idempotency
    ON admission_tickets (api_key_id, task_id, session_id)
    WHERE state IN ('pending', 'admitted', 'claimed') AND session_id IS NOT NULL;
