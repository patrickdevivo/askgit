-- Walk first-parent history from the tip commit and list recent merge commits.
WITH RECURSIVE tip AS (
  SELECT c.commit_hash
  FROM commits c
  LEFT JOIN parents p ON p.parent_hash = c.commit_hash
  WHERE p.commit_hash IS NULL
  LIMIT 1
),
first_parent(commit_hash, depth) AS (
  SELECT commit_hash, 0 FROM tip
  UNION ALL
  SELECT p.parent_hash, fp.depth + 1
  FROM first_parent fp
  JOIN parents p ON p.commit_hash = fp.commit_hash AND p.parent_number = 1
  WHERE fp.depth < 500
)
SELECT fp.depth,
       c.commit_hash,
       c.committed_at,
       c.subject
FROM first_parent fp
JOIN commits c USING (commit_hash)
WHERE c.parent_count > 1
ORDER BY fp.depth
LIMIT 20
