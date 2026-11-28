CREATE TABLE IF NOT EXISTS users (
    telegram_id INTEGER PRIMARY KEY,
    username TEXT,
    first_name TEXT,
    last_name TEXT,
    created_at INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    selected_dictionary_id INTEGER
);

CREATE TABLE IF NOT EXISTS user_words (
    id INTEGER PRIMARY KEY,
    telegram_id INTEGER NOT NULL,
    hanzi TEXT NOT NULL,
    pinyin TEXT NOT NULL,
    translation TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(telegram_id, hanzi, pinyin, translation)
);

CREATE TABLE IF NOT EXISTS words (
    id INTEGER PRIMARY KEY, hanzi TEXT NOT NULL, pinyin TEXT NOT NULL,
    translation TEXT NOT NULL, UNIQUE(hanzi, pinyin, translation)
);

CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT OR IGNORE INTO settings VALUES ('time', '09:00'), ('zone', 'UTC');

CREATE TABLE IF NOT EXISTS chats (
    id INTEGER PRIMARY KEY, subscribed INTEGER NOT NULL DEFAULT 0,
    mode TEXT, last_review TEXT
);

CREATE TABLE IF NOT EXISTS dictionaries (
    id INTEGER PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('personal','shared')),
    owner_id INTEGER, created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
);

CREATE TABLE IF NOT EXISTS dictionary_members (
    dictionary_id INTEGER NOT NULL REFERENCES dictionaries(id) ON DELETE CASCADE,
    telegram_id INTEGER NOT NULL, role TEXT NOT NULL CHECK(role IN ('owner','member')),
    joined_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
    PRIMARY KEY(dictionary_id, telegram_id)
);
CREATE INDEX IF NOT EXISTS idx_dictionary_members_user ON dictionary_members(telegram_id);

CREATE TABLE IF NOT EXISTS dictionary_invites (
    code TEXT PRIMARY KEY, dictionary_id INTEGER NOT NULL REFERENCES dictionaries(id) ON DELETE CASCADE,
    created_by INTEGER NOT NULL, created_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
    expires_at INTEGER NOT NULL, redeemed_by INTEGER
);

CREATE TABLE IF NOT EXISTS dictionary_words (
    id INTEGER PRIMARY KEY, dictionary_id INTEGER NOT NULL REFERENCES dictionaries(id) ON DELETE CASCADE,
    hanzi TEXT NOT NULL, pinyin TEXT NOT NULL, translation TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
    UNIQUE(dictionary_id, hanzi, pinyin, translation)
);
CREATE INDEX IF NOT EXISTS idx_dictionary_words_dictionary ON dictionary_words(dictionary_id);

CREATE TABLE IF NOT EXISTS imports (
    token TEXT PRIMARY KEY, dictionary_id INTEGER REFERENCES dictionaries(id),
    scope_type TEXT NOT NULL, scope_id INTEGER NOT NULL, words TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending', created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
);
CREATE INDEX IF NOT EXISTS idx_imports_scope ON imports(scope_type, scope_id, status);

CREATE TABLE IF NOT EXISTS channel_words (
    id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL, hanzi TEXT NOT NULL,
    pinyin TEXT NOT NULL, translation TEXT NOT NULL, created_at TEXT NOT NULL,
    UNIQUE(channel_id, hanzi, pinyin, translation)
);

CREATE TABLE IF NOT EXISTS channels (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 0,
    subscribed INTEGER NOT NULL DEFAULT 1, last_review TEXT
);

CREATE TABLE IF NOT EXISTS app_migrations (
    migration TEXT PRIMARY KEY, applied_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
);

CREATE TABLE IF NOT EXISTS channel_links (
    channel_id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT '',
    dictionary_id INTEGER REFERENCES dictionaries(id), enabled INTEGER NOT NULL DEFAULT 0,
    last_review TEXT
);
