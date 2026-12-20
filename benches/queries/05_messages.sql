SELECT count(*) AS n
FROM commits
WHERE regexp_matches(message, 'fix|revert|regression', 'i');
