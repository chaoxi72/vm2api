-- Product-level limits for managed API keys.
-- Zero means unlimited, matching the existing RPM and concurrency semantics.
ALTER TABLE api_keys
    ADD COLUMN IF NOT EXISTS tpm INTEGER NOT NULL DEFAULT 0;

ALTER TABLE api_keys
    DROP CONSTRAINT IF EXISTS api_keys_tpm_nonnegative;
ALTER TABLE api_keys
    ADD CONSTRAINT api_keys_tpm_nonnegative CHECK (tpm >= 0);

-- A user receives one active key. Existing duplicate rows are left intact so
-- this migration remains deployable on installations created before the policy.
-- New inserts and updates are serialized by an advisory transaction lock.
CREATE OR REPLACE FUNCTION enforce_one_active_api_key_per_user()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.user_id IS NOT NULL
       AND NULLIF(BTRIM(NEW.user_id), '') IS NOT NULL
       AND COALESCE(NEW.status, 'active') = 'active'
       AND NEW.deleted_at IS NULL THEN
        PERFORM pg_advisory_xact_lock(
            hashtext('vm2api:active_api_key_user'),
            hashtext(BTRIM(NEW.user_id))
        );
        IF EXISTS (
            SELECT 1
            FROM api_keys k
            WHERE k.user_id = NEW.user_id
              AND k.id <> NEW.id
              AND COALESCE(k.status, 'active') = 'active'
              AND k.deleted_at IS NULL
        ) THEN
            RAISE EXCEPTION 'user already has an active api key: %', NEW.user_id
                USING ERRCODE = '23505', CONSTRAINT = 'one_active_api_key_per_user';
        END IF;
    END IF;
    RETURN NEW;
END $$;

DROP TRIGGER IF EXISTS enforce_one_active_api_key_per_user ON api_keys;
CREATE TRIGGER enforce_one_active_api_key_per_user
    BEFORE INSERT OR UPDATE OF user_id, status, deleted_at ON api_keys
    FOR EACH ROW EXECUTE FUNCTION enforce_one_active_api_key_per_user();

CREATE INDEX IF NOT EXISTS idx_api_keys_user_active
    ON api_keys (user_id)
    WHERE user_id IS NOT NULL AND deleted_at IS NULL AND status = 'active';
