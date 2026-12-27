-- A worker that was killed left its job active until it expired, up to six
-- hours later, and the account's next file operations waited behind it. The
-- worker now says every few seconds that it still works on a job.
ALTER TABLE job_queue ADD COLUMN IF NOT EXISTS heartbeat_at TIMESTAMPTZ;
