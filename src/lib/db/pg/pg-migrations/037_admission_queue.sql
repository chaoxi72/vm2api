-- Durable local admission tickets. The gateway owns scheduling policy while
-- PostgreSQL preserves queue state and auditability across restarts.
ALTER TABLE api_keys ADD COLUMN IF NOT EXISTS tpm BIGINT NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS admission_tickets (
  ticket_id TEXT PRIMARY KEY,
  request_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  api_key_id TEXT,
  task_id TEXT,
  turn_id TEXT,
  session_id TEXT,
  pool_id TEXT,
  model TEXT,
  model_family TEXT NOT NULL DEFAULT 'openai',
  state TEXT NOT NULL DEFAULT 'queued',
  enqueue_seq BIGINT NOT NULL,
  estimated_input_tokens BIGINT,
  estimated_output_tokens BIGINT,
  account_id TEXT,
  lease_id TEXT,
  reason TEXT,
  error_code TEXT,
  error_message TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  admitted_at TEXT,
  claimed_at TEXT,
  started_at TEXT,
  finished_at TEXT,
  expires_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_admission_tickets_request ON admission_tickets (request_id);
CREATE INDEX IF NOT EXISTS idx_admission_tickets_state_seq ON admission_tickets (state, enqueue_seq);
CREATE INDEX IF NOT EXISTS idx_admission_tickets_user_state ON admission_tickets (user_id, state, enqueue_seq);
CREATE INDEX IF NOT EXISTS idx_admission_tickets_session ON admission_tickets (session_id, created_at DESC);

-- Enforce the one active managed key per user rule on clean installations.
-- Existing installations with duplicates keep the application-level guard until
-- an operator resolves the duplicate rows, so migration does not revoke keys.
DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1
    FROM api_keys
    WHERE deleted_at IS NULL AND status = 'active' AND user_id IS NOT NULL
    GROUP BY user_id
    HAVING COUNT(*) > 1
  ) THEN
    CREATE UNIQUE INDEX IF NOT EXISTS idx_api_keys_one_active_per_user
      ON api_keys (user_id)
      WHERE deleted_at IS NULL AND status = 'active' AND user_id IS NOT NULL;
  END IF;
END $$;
