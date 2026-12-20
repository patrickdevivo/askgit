SELECT object_type, count(*) AS refs, count(DISTINCT commit_hash) AS targets
FROM refs
GROUP BY object_type
ORDER BY object_type
