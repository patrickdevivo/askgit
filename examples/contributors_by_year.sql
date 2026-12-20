-- Top three contributors (by raw author email) per UTC commit year.
SELECT year(committed_at) AS yr,
       author_email,
       count(*) AS commit_count
FROM commits
WHERE parent_count < 2
GROUP BY yr, author_email
QUALIFY row_number() OVER (PARTITION BY yr ORDER BY commit_count DESC, author_email) <= 3
ORDER BY yr DESC, commit_count DESC, author_email
