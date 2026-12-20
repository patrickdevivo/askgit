SELECT author_email, count(*) AS n
FROM commits GROUP BY author_email
ORDER BY n DESC, author_email
LIMIT 10;
