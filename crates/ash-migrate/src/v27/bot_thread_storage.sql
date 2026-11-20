CREATE TABLE IF NOT EXISTS bot_threads (
    session_id TEXT PRIMARY KEY REFERENCES bots(session_id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE RESTRICT,
    CHECK(session_id <> owner_id)
);
CREATE INDEX IF NOT EXISTS bot_threads_by_owner ON bot_threads(owner_id);
CREATE TABLE IF NOT EXISTS bot_channel_accounts (
    account_id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    transport TEXT NOT NULL CHECK(json_valid(transport))
);
CREATE TABLE IF NOT EXISTS bot_account_threads (
    session_id TEXT PRIMARY KEY REFERENCES bot_threads(session_id) ON DELETE CASCADE,
    account_id TEXT NOT NULL,
    conversation TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS bot_account_threads_route ON bot_account_threads(account_id,conversation);

DROP VIEW IF EXISTS bot_account_thread_senders;
DROP VIEW IF EXISTS bot_channel_policies;
DROP TABLE IF EXISTS bot_qq_chat_scope;
CREATE VIEW IF NOT EXISTS bot_private_channel_inputs AS
SELECT i.input_id, c.bot_id AS session_id, t.owner_id
FROM channel_inputs i
JOIN channels c ON c.id=i.channel_id AND c.enabled=1
JOIN bot_account_threads r ON r.session_id=c.bot_id AND r.conversation=i.conversation
JOIN bot_threads t ON t.session_id=r.session_id
JOIN bot_channel_accounts a ON a.account_id=r.account_id AND a.bot_id=t.owner_id
WHERE i.sender<>'' AND (
      (substr(a.account_id,1,3)='qq:' AND r.conversation='c2c:' || i.sender)
   OR (substr(a.account_id,1,7)='feishu:' AND r.conversation='p2p:' || i.sender)
   OR (substr(a.account_id,1,7)='weixin:' AND r.conversation=i.sender)
);
