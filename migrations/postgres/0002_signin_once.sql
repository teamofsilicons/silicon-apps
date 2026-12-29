-- The digest of the secret that only the browser which started a sign-in holds in a cookie,
-- whether the sign-in has already finished, and a short claim while one copy exchanges the code.
-- Only adds columns, so the version before still runs on this database: it leaves browser_hash
-- empty, and such an in-flight sign-in is asked to start again.
ALTER TABLE oauth_pending
    ADD COLUMN IF NOT EXISTS browser_hash TEXT,
    ADD COLUMN IF NOT EXISTS finished BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS claimed_until BIGINT NOT NULL DEFAULT 0;
