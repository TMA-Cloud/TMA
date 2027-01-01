-- Unsharing a folder took the items in it off every link but left their own links
-- behind: each still showed a name and a size, and opened again once its item was
-- shared anew. A link is made together with its item's membership, so one whose
-- item is not a member was unshared.

-- As sharing does first, so none of these is being shared again meanwhile.
SELECT 1 FROM users WHERE id IN (SELECT user_id FROM share_links) ORDER BY id FOR NO KEY UPDATE;

CREATE TEMP TABLE memberless ON COMMIT DROP AS
SELECT sl.id FROM share_links sl
 WHERE NOT EXISTS (SELECT 1 FROM share_link_files slf WHERE slf.share_id = sl.id AND slf.file_id = sl.file_id);

-- Something moved out of the folder before it was unshared, and back in later, is still on such a link.
UPDATE files f SET shared = FALSE, shared_at = NULL
 WHERE f.id IN (SELECT slf.file_id FROM share_link_files slf JOIN memberless m ON m.id = slf.share_id)
   AND NOT EXISTS (SELECT 1 FROM share_link_files slf WHERE slf.file_id = f.id AND slf.share_id NOT IN (SELECT id FROM memberless));

DELETE FROM share_links WHERE id IN (SELECT id FROM memberless);
