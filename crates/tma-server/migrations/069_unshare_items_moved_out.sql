-- Items moved out of a shared folder stayed reachable through its link. A link
-- covers its root and what is inside it, so every other membership goes.
CREATE TEMP TABLE covered ON COMMIT DROP AS
WITH RECURSIVE tree(share_id, id, visited) AS (
  SELECT sl.id, sl.file_id, ARRAY[sl.file_id] FROM share_links sl
  UNION ALL
  SELECT tree.share_id, child.id, tree.visited || child.id
    FROM files child JOIN tree ON child.parent_id = tree.id
   WHERE NOT child.id = ANY(tree.visited)
) SELECT share_id, id AS file_id FROM tree;

CREATE TEMP TABLE uncovered ON COMMIT DROP AS
SELECT slf.share_id, slf.file_id FROM share_link_files slf
 WHERE NOT EXISTS (SELECT 1 FROM covered c WHERE c.share_id = slf.share_id AND c.file_id = slf.file_id);

DELETE FROM share_link_files slf USING uncovered u WHERE slf.share_id = u.share_id AND slf.file_id = u.file_id;

UPDATE files f SET shared = FALSE, shared_at = NULL
 WHERE f.shared AND f.id IN (SELECT file_id FROM uncovered)
   AND NOT EXISTS (SELECT 1 FROM share_link_files slf WHERE slf.file_id = f.id);
