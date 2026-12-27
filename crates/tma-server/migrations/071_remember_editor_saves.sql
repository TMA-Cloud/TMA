-- Which ONLYOFFICE session saved a file last, as "document key@content version".
-- A session whose edit lock is gone may save over the file only while its contents
-- are the ones it opened or saved itself; any other save raises the version.
ALTER TABLE files ADD COLUMN IF NOT EXISTS editor_save TEXT;
