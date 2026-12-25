-- Startup fence. Never rebuild an empty Redis board while its previous
-- generation may still have executing requests on another gateway.
CREATE TABLE IF NOT EXISTS execution_board_epochs (
    board text PRIMARY KEY,
    epoch text NOT NULL CHECK (epoch <> ''),
    registered_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
