-- Recent annotated tags with tagger metadata and target commit subject.
SELECT t.tag_name,
       t.tagged_at,
       t.tagger_email,
       t.target_hash,
       c.subject
FROM tags t
LEFT JOIN commits c ON t.target_hash = c.commit_hash
WHERE t.tag_hash IS NOT NULL
ORDER BY t.tagged_at DESC NULLS LAST, t.tag_name
LIMIT 20
