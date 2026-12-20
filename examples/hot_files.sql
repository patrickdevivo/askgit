-- Surviving files with the most non-merge commits and distinct raw authors.
-- Omitting additions/deletions avoids line-diff work.
WITH bounded AS (
  SELECT commit_hash, path
  FROM changes
  QUALIFY count(*) OVER (PARTITION BY commit_hash) <= 20
)
SELECT path,
       count(*) AS commits,
       count(DISTINCT author_email) AS authors
FROM bounded
JOIN files USING (path)
JOIN commits USING (commit_hash)
GROUP BY path
ORDER BY commits DESC, path
LIMIT 20
