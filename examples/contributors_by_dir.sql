-- Top three contributors per top-level directory across files present at the tip.
WITH activity AS (
  SELECT CASE WHEN contains(path, '/') THEN split_part(path, '/', 1) ELSE '.' END AS area,
         author_email,
         count(DISTINCT commit_hash) AS commits,
         count(DISTINCT path) AS paths
  FROM changes
  JOIN files USING (path)
  JOIN commits USING (commit_hash)
  GROUP BY area, author_email
)
SELECT *
FROM activity
QUALIFY row_number() OVER (PARTITION BY area ORDER BY commits DESC, author_email) <= 3
ORDER BY area, commits DESC, author_email
