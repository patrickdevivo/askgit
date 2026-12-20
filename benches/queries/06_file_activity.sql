SELECT path, count(*) AS touches
FROM changes
GROUP BY path
ORDER BY touches DESC, path
LIMIT 10;
