SELECT sum(additions) AS added, sum(deletions) AS removed,
       count(*) - count(additions) AS unmeasured
FROM changes;
