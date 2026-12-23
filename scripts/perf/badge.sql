-- App 图标上的数字：imbo-server/src/push.rs 的 badge()，照 036172c 拼好的整句。
PREPARE badge(integer, integer[], uuid[]) AS
WITH c AS MATERIALIZED (
           SELECT c.*, coalesce(cp.read_up_to, 0) AS read_up_to, coalesce(cp.pinned, false) AS pinned,
       coalesce(cp.marked_unread, false) AS marked_unread,
       imbo_notify_level(c.kind, cp.notify, coalesce(cp.muted, false)) AS level
FROM conversations c LEFT JOIN conversation_prefs cp ON cp.account_id = $1 AND cp.conversation_id = c.id WHERE c.id IN (
             SELECT id FROM conversations WHERE account_lo = $1 AND account_hi <> $1
             UNION ALL SELECT id FROM conversations WHERE account_hi = $1 AND account_lo <> $1
             UNION ALL SELECT p.conversation_id FROM channel_people p WHERE p.account_id = $1 AND p.group_id IS NULL
             UNION ALL SELECT g.id FROM group_members gm JOIN conversations g ON g.in_group = gm.group_id
               LEFT JOIN conversations up ON up.id = g.channel_id
               LEFT JOIN group_prefs gp ON gp.group_id = gm.group_id AND gp.account_id = $1
               WHERE gm.account_id = $1 AND g.archived_at IS NULL AND g.closed_at IS NULL
                 AND up.archived_at IS NULL AND NOT coalesce(gp.muted, false))
             AND (c.last_id > coalesce(cp.read_up_to, 0) OR c.kind IN ('direct', 'group'))
         ), waiting AS (SELECT m.conversation_id AS id, count(*) AS n, count(*) FILTER (WHERE m.event IS NULL) AS said
FROM deliveries d JOIN messages m ON m.id = d.message_id
WHERE d.agent_id = ANY (ARRAY(SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal'))
  AND d.state IN ('pending', 'pushed') GROUP BY m.conversation_id), wants AS (
           SELECT m.from_agent_id AS id FROM deliveries d JOIN messages m ON m.id = d.message_id
           WHERE d.agent_id = ANY (ARRAY(SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal'))
             AND d.state IN ('pending', 'pushed') AND m.from_account = $1
           UNION SELECT q.agent_id FROM asks q JOIN devices d ON d.id = q.device_id
           WHERE q.account_id = $1 AND q.answered_at IS NULL AND q.ended_at IS NULL AND d.revoked_at IS NULL
           UNION SELECT unnest($3::uuid[]))
         SELECT (coalesce((SELECT sum(CASE WHEN c.level = 'none' THEN 0
                                           WHEN c.level = 'mentions' AND c.kind IN ('group', 'channel') THEN n.at
                                           ELSE n.unread END)
                           FROM c
                           LEFT JOIN waiting w ON w.id = c.id
                           LEFT JOIN channel_people p ON p.conversation_id = c.id AND p.account_id = $1
                           CROSS JOIN LATERAL (SELECT
  CASE WHEN c.kind = 'topic' AND p.account_id IS NULL THEN 0 ELSE least(999, coalesce(w.said, 0) + CASE
    WHEN c.last_id > c.read_up_to THEN (SELECT count(*) FROM (
      SELECT 1 FROM messages m
      WHERE m.conversation_id = c.id AND m.id > c.read_up_to
        AND (m.from_account <> $1
             OR (c.kind <> 'direct' AND m.from_agent_id IS NOT NULL AND EXISTS (
                 SELECT 1 FROM message_mentions mm
                 WHERE mm.message_id = m.id AND mm.account_id = $1 AND mm.agent_id IS NULL)))
        AND (c.kind = 'direct' OR m.from_account <> ALL ($2))
        AND (c.kind NOT IN ('direct', 'group') OR NOT EXISTS (
             SELECT 1 FROM deliveries d WHERE d.message_id = m.id AND d.agent_id = ANY (ARRAY(
               SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal'))))
      LIMIT 999) AS counted)
    ELSE 0 END) END AS unread,
  CASE WHEN c.kind = 'direct' OR (c.kind = 'topic' AND p.account_id IS NULL)
         OR c.last_id IS NULL OR c.last_id <= c.read_up_to THEN 0
    ELSE (SELECT count(*) FROM (
      SELECT 1 FROM message_mentions mm
      WHERE mm.account_id = $1 AND mm.agent_id IS NULL AND mm.conversation_id = c.id
        AND mm.message_id > c.read_up_to
        AND (cardinality($2::integer[]) = 0 OR NOT EXISTS (
             SELECT 1 FROM messages m WHERE m.id = mm.message_id AND m.from_account = ANY ($2)))
        AND (c.kind <> 'group' OR NOT EXISTS (
             SELECT 1 FROM deliveries d
             WHERE d.message_id = mm.message_id AND d.agent_id = ANY (ARRAY(
               SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal')) AND d.state = 'delivered'))
      LIMIT 999) AS counted) END AS at) n), 0)
                 + (SELECT count(*) FROM agents a JOIN wants w ON w.id = a.id
                    WHERE a.account_id = $1 AND a.tool <> 'terminal'
                      AND (a.online OR a.last_online_at > now() - interval '7 days'))
                 + (SELECT count(*) FROM jobs j JOIN programs p ON p.id = j.program_id
                    WHERE p.account_id = $1 AND j.state = 'waiting')
                 + (SELECT count(*) FROM requests r WHERE r.status = 'pending'
                    AND (r.to_account = $1 OR (r.kind = 'join' AND EXISTS (SELECT 1 FROM group_members m WHERE m.group_id = r.group_id
        AND m.account_id = $1 AND m.role IN ('owner', 'admin'))))))::bigint;
