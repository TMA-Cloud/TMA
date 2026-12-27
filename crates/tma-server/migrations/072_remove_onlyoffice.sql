-- ONLYOFFICE is gone: its address and secret, the sessions that saved a file, and
-- the jobs that saved open documents every few minutes.
ALTER TABLE app_settings DROP COLUMN IF EXISTS onlyoffice_jwt_secret, DROP COLUMN IF EXISTS onlyoffice_url;
ALTER TABLE files DROP COLUMN IF EXISTS editor_save;
DELETE FROM job_schedules WHERE queue = 'onlyoffice-forcesave';
DELETE FROM job_queue WHERE queue = 'onlyoffice-forcesave';
