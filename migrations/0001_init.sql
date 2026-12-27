-- D1 schema of the FCM service. Same tables as src/db.rs::migrate, with the
-- columns that older databases received through ALTER TABLE already in place.

CREATE TABLE IF NOT EXISTS notifications_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app TEXT NOT NULL,
    target TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL,
    response TEXT,
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    payload TEXT,
    sender_uid TEXT,
    sender_email TEXT,
    kind TEXT,
    "ref" TEXT
);

CREATE TABLE IF NOT EXISTS topics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app TEXT NOT NULL,
    name TEXT NOT NULL,
    UNIQUE(app, name)
);

CREATE TABLE IF NOT EXISTS app_configs (
    app TEXT PRIMARY KEY, config TEXT NOT NULL,           -- JSON without templates
    version INTEGER NOT NULL DEFAULT 1,
    updated_by TEXT NOT NULL, updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS templates (
    app TEXT NOT NULL, key TEXT NOT NULL, definition TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1, version INTEGER NOT NULL,
    updated_by TEXT NOT NULL, updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    last_used_at DATETIME,
    PRIMARY KEY (app, key)
);

CREATE TABLE IF NOT EXISTS config_versions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app TEXT NOT NULL, section TEXT NOT NULL,             -- identity | data_source | ... | template:<key>
    content TEXT NOT NULL, changed_by TEXT NOT NULL, created_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT, actor TEXT NOT NULL, app TEXT, action TEXT NOT NULL,
    detail TEXT, created_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS tool_users (
    id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL, role TEXT NOT NULL CHECK (role IN ('owner','manager')),
    must_change_password INTEGER NOT NULL DEFAULT 1, test_uid TEXT,
    disabled INTEGER NOT NULL DEFAULT 0, created_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS tool_user_apps (
    user_id INTEGER NOT NULL REFERENCES tool_users(id) ON DELETE CASCADE, app TEXT NOT NULL,
    PRIMARY KEY (user_id, app)
);

CREATE TABLE IF NOT EXISTS app_keys (
    id INTEGER PRIMARY KEY AUTOINCREMENT, app TEXT NOT NULL, name TEXT NOT NULL,
    key_hash TEXT UNIQUE NOT NULL, hint TEXT NOT NULL, created_by TEXT NOT NULL,
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP, last_used_at DATETIME,
    revoked_at DATETIME
);

CREATE TABLE IF NOT EXISTS app_disabled (
    app TEXT PRIMARY KEY,
    disabled_by TEXT NOT NULL,
    disabled_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS app_credentials (
    app TEXT PRIMARY KEY,
    uploaded_by TEXT NOT NULL,
    uploaded_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS tool_sessions (
    id_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES tool_users(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL, reauth_at INTEGER, created_at INTEGER NOT NULL,
    ip TEXT, user_agent TEXT
);

CREATE TABLE IF NOT EXISTS devices (
    app TEXT NOT NULL, token TEXT NOT NULL, uid TEXT NOT NULL,
    platform TEXT NOT NULL, created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    last_seen DATETIME DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (app, token)
);

CREATE TABLE IF NOT EXISTS template_dedupe (
    app TEXT NOT NULL,
    template TEXT NOT NULL,
    key_hash TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (app, template, key_hash)
);

CREATE TABLE IF NOT EXISTS campaigns (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app TEXT NOT NULL, entity_id TEXT NOT NULL, sender_uid TEXT NOT NULL,
    title TEXT NOT NULL, body TEXT NOT NULL, image TEXT,
    data TEXT NOT NULL, audience TEXT NOT NULL, condition TEXT NOT NULL,
    status TEXT NOT NULL, review_note TEXT, reviewer TEXT, fcm_response TEXT,
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP, decided_at DATETIME, sent_at DATETIME
);

CREATE TABLE IF NOT EXISTS campaign_blocks (
    app TEXT NOT NULL, entity_id TEXT NOT NULL, reason TEXT,
    blocked_by TEXT, created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (app, entity_id)
);

CREATE INDEX IF NOT EXISTS idx_app_keys_app ON app_keys(app);
CREATE INDEX IF NOT EXISTS idx_tool_sessions_user ON tool_sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_devices_uid ON devices(app, uid);
CREATE INDEX IF NOT EXISTS idx_campaigns_entity ON campaigns(app, entity_id, created_at);
CREATE INDEX IF NOT EXISTS idx_campaigns_status ON campaigns(app, status);
