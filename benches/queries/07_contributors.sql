WITH touches AS (
  SELECT DISTINCT commit_hash,
    CASE WHEN contains(path, '/') THEN split_part(path, '/', 1) ELSE '.' END AS directory
  FROM changes
)
SELECT directory, author_email, count(*) AS n
FROM touches JOIN commits USING (commit_hash)
GROUP BY directory, author_email
QUALIFY row_number() OVER (PARTITION BY directory ORDER BY n DESC, author_email) <= 3
ORDER BY directory, n DESC, author_email;
