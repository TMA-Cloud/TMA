-- ONLYOFFICE is gone: its address and secret, the sessions that saved a file, and
-- the jobs that saved open documents every few minutes. Its two settings columns stay,
-- empty: 4.0.7 reads them with the rest, and without them would run on default settings,
-- open to sign-ups, when someone goes back to it.
UPDATE app_settings SET onlyoffice_jwt_secret = NULL, onlyoffice_url = NULL;
ALTER TABLE files DROP COLUMN IF EXISTS editor_save;
DELETE FROM job_schedules WHERE queue = 'onlyoffice-forcesave';
DELETE FROM job_queue WHERE queue = 'onlyoffice-forcesave';
