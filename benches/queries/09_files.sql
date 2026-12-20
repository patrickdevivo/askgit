SELECT object_type, mode, count(*) AS paths, count(DISTINCT object_hash) AS objects
FROM files
GROUP BY object_type, mode
ORDER BY object_type, mode
