use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior::Immediate, params};
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub type Word = [String; 3];

#[derive(Clone)]
pub struct Store(PathBuf);

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let store = Self(path);
        let parent = store
            .0
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut db = store.connect()?;
        let tx = db.transaction_with_behavior(Immediate)?;
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')",
            [],
            |r| r.get(0),
        )?;
        let cleaned = if column_exists(&tx, "app_migrations", "migration")? {
            migrated(&tx, "discard-legacy-v2")?
        } else {
            false
        };
        if existing && !cleaned {
            store.backup(parent)?;
        }
        tx.execute_batch(include_str!("schema.sql"))?;
        if !column_exists(&tx, "channel_links", "dictionary_id")? {
            tx.execute_batch("ALTER TABLE channel_links ADD COLUMN dictionary_id INTEGER REFERENCES dictionaries(id);
                UPDATE channel_links SET enabled=0;")?;
        }
        if !column_exists(&tx, "imports", "dictionary_id")? {
            tx.execute_batch(
                "ALTER TABLE imports ADD COLUMN dictionary_id INTEGER REFERENCES dictionaries(id);",
            )?;
        }
        if !column_exists(&tx, "users", "selected_dictionary_id")? {
            tx.execute_batch("ALTER TABLE users ADD COLUMN selected_dictionary_id INTEGER;")?;
        }
        if !migrated(&tx, "dictionary-v1")? {
            tx.execute_batch(
                "
                INSERT OR IGNORE INTO channel_links(channel_id,title,enabled,last_review)
                    SELECT id,title,0,last_review FROM channels;
                UPDATE channel_links SET enabled=0 WHERE dictionary_id IS NULL;
                DELETE FROM words;
                DELETE FROM channel_words;
                DELETE FROM imports WHERE dictionary_id IS NULL;
                INSERT INTO app_migrations(migration) VALUES ('dictionary-v1');
            ",
            )?;
        }
        if !migrated(&tx, "rust-personal-v1")? {
            tx.execute_batch("
                INSERT INTO dictionaries(name,kind,owner_id)
                    SELECT 'Личный словарь','personal',telegram_id FROM users
                    WHERE NOT EXISTS(SELECT 1 FROM dictionaries WHERE kind='personal' AND owner_id=telegram_id);
                INSERT OR IGNORE INTO dictionary_members(dictionary_id,telegram_id,role)
                    SELECT id,owner_id,'owner' FROM dictionaries WHERE kind='personal' AND owner_id IS NOT NULL;
                INSERT OR IGNORE INTO dictionary_words(dictionary_id,hanzi,pinyin,translation,created_at)
                    SELECT DISTINCT d.id,w.hanzi,w.pinyin,w.translation,w.created_at FROM user_words w
                    JOIN dictionaries d ON d.kind='personal' AND d.owner_id=w.telegram_id
                    WHERE NOT EXISTS(SELECT 1 FROM dictionary_words x WHERE x.dictionary_id=d.id
                        AND x.hanzi=w.hanzi AND x.pinyin=w.pinyin AND x.translation=w.translation);
                UPDATE users SET selected_dictionary_id=(SELECT id FROM dictionaries WHERE kind='personal' AND owner_id=telegram_id)
                    WHERE selected_dictionary_id IS NULL;
                INSERT INTO app_migrations(migration) VALUES ('rust-personal-v1');
            ")?;
        }
        if !cleaned {
            tx.execute_batch("
                UPDATE channel_links SET enabled=0,dictionary_id=NULL WHERE dictionary_id IN (SELECT id FROM dictionaries WHERE kind='legacy');
                DELETE FROM imports WHERE dictionary_id IN (SELECT id FROM dictionaries WHERE kind='legacy') OR dictionary_id IS NULL;
                DELETE FROM dictionary_words WHERE dictionary_id IN (SELECT id FROM dictionaries WHERE kind='legacy');
                DELETE FROM dictionary_members WHERE dictionary_id IN (SELECT id FROM dictionaries WHERE kind='legacy');
                DELETE FROM dictionary_invites WHERE dictionary_id IN (SELECT id FROM dictionaries WHERE kind='legacy');
                DELETE FROM dictionaries WHERE kind='legacy';
                INSERT INTO app_migrations(migration) VALUES ('discard-legacy-v2');
            ")?;
        }
        tx.commit()?;
        Ok(store)
    }

    fn backup(&self, parent: &Path) -> Result<()> {
        let mut path = self.0.as_os_str().to_os_string();
        path.push(".pre-dictionary-v1.sqlite3");
        let path = PathBuf::from(path);
        if !path.exists() {
            let temporary = tempfile::NamedTempFile::new_in(parent)?;
            self.connect()?
                .backup(rusqlite::MAIN_DB, temporary.path(), None)?;
            verify_backup(temporary.path())?;
            temporary.persist_noclobber(&path)?;
        }
        verify_backup(&path)
    }

    pub fn connect(&self) -> Result<Connection> {
        let db = Connection::open(&self.0)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch("PRAGMA foreign_keys=ON;")?;
        Ok(db)
    }

    pub fn write<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(Immediate)?;
        let output = work(&tx)?;
        tx.commit()?;
        Ok(output)
    }
}

fn verify_backup(path: &Path) -> Result<()> {
    let backup = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let result: String = backup.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(result == "ok", "SQLite backup failed integrity check");
    Ok(())
}

fn column_exists(db: &Connection, table: &str, column: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
        params![table, column],
        |r| r.get(0),
    )?)
}

fn migrated(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM app_migrations WHERE migration=?)",
        [name],
        |r| r.get(0),
    )?)
}

pub fn personal(db: &Connection, user: i64) -> Result<i64> {
    db.execute("INSERT OR IGNORE INTO users(telegram_id, username, first_name, last_name, created_at,last_seen)
        VALUES (?, '', '', '', unixepoch(),unixepoch())", [user])?;
    let existing = db
        .query_row(
            "SELECT id FROM dictionaries WHERE kind='personal' AND owner_id=?",
            [user],
            |r| r.get(0),
        )
        .optional()?;
    let dictionary = match existing {
        Some(id) => id,
        None => create_dictionary(db, user, "Личный словарь", "personal")?,
    };
    db.execute("UPDATE users SET selected_dictionary_id=?1 WHERE telegram_id=?2 AND
        NOT EXISTS(SELECT 1 FROM dictionary_members WHERE dictionary_id=users.selected_dictionary_id AND telegram_id=?2)", params![dictionary,user])?;
    Ok(dictionary)
}

pub fn create_dictionary(db: &Connection, user: i64, name: &str, kind: &str) -> Result<i64> {
    db.execute(
        "INSERT INTO dictionaries(name,kind,owner_id) VALUES (?,?,?)",
        params![name, kind, user],
    )?;
    let id = db.last_insert_rowid();
    db.execute(
        "INSERT INTO dictionary_members(dictionary_id,telegram_id,role) VALUES (?,?,'owner')",
        params![id, user],
    )?;
    Ok(id)
}

pub fn selected(db: &Connection, user: i64) -> Result<i64> {
    Ok(db.query_row(
        "SELECT selected_dictionary_id FROM users WHERE telegram_id=?",
        [user],
        |r| r.get(0),
    )?)
}

pub fn role(db: &Connection, dictionary: i64, user: i64) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT role FROM dictionary_members WHERE dictionary_id=? AND telegram_id=?",
            params![dictionary, user],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn add_words(db: &Connection, id: i64, words: &[Word]) -> Result<usize> {
    let mut statement = db.prepare_cached("INSERT OR IGNORE INTO dictionary_words(dictionary_id,hanzi,pinyin,translation) VALUES (?,?,?,?)")?;
    let mut count = 0;
    for [hanzi, pinyin, translation] in words {
        count += statement.execute(params![id, hanzi, pinyin, translation])?;
    }
    Ok(count)
}

pub fn rows(db: &Connection, sql: &str, values: impl Params) -> Result<Vec<Value>> {
    use rusqlite::types::ValueRef;
    let mut statement = db.prepare(sql)?;
    let names: Vec<_> = statement
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut result = statement.query(values)?;
    let mut output = Vec::new();
    while let Some(row) = result.next()? {
        let mut fields = Map::new();
        for (index, name) in names.iter().enumerate() {
            let value = match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(value) => json!(value),
                ValueRef::Real(value) => json!(value),
                ValueRef::Text(value) => json!(std::str::from_utf8(value)?),
                ValueRef::Blob(_) => anyhow::bail!("Unexpected SQLite blob"),
            };
            fields.insert(name.clone(), value);
        }
        output.push(Value::Object(fields));
    }
    Ok(output)
}

pub fn words(db: &Connection, dictionary: i64, page: Option<i64>) -> Result<Vec<Value>> {
    const SELECT: &str =
        "SELECT id,hanzi,pinyin,translation FROM dictionary_words WHERE dictionary_id=?";
    match page {
        Some(page) => rows(
            db,
            &format!("{SELECT} ORDER BY id DESC LIMIT 100 OFFSET ?"),
            params![dictionary, (page - 1) * 100],
        ),
        None => rows(
            db,
            &format!("{SELECT} ORDER BY random() LIMIT 5"),
            [dictionary],
        ),
    }
}

pub fn link_channel(db: &Connection, channel: i64, title: &str, dictionary: i64) -> Result<()> {
    db.execute("INSERT INTO channel_links(channel_id,title,dictionary_id,enabled) VALUES (?,?,?,1)
        ON CONFLICT(channel_id) DO UPDATE SET title=excluded.title,dictionary_id=excluded.dictionary_id,enabled=1",
        params![channel,title,dictionary])?;
    Ok(())
}

pub fn enabled_dictionary(db: &Connection, channel: i64) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT dictionary_id FROM channel_links WHERE channel_id=? AND enabled=1",
            [channel],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten())
}

pub fn confirm_import(db: &Connection, token: &str, scope: &str, id: i64) -> Result<usize> {
    let pending = db.query_row("SELECT dictionary_id,words FROM imports
        WHERE token=? AND scope_type=? AND scope_id=? AND status='pending' AND created_at>=unixepoch()-900",
        params![token,scope,id], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?))).optional()?;
    let Some((Some(dictionary), words)) = pending else {
        return Ok(0);
    };
    let authorized = if scope == "channel" {
        enabled_dictionary(db, id)? == Some(dictionary)
    } else {
        role(db, dictionary, id)?.is_some()
    };
    if !authorized {
        return Ok(0);
    }
    let words: Vec<Word> = serde_json::from_str(&words).context("Invalid stored import")?;
    let count = add_words(db, dictionary, &words)?;
    db.execute(
        "UPDATE imports SET status='confirmed' WHERE token=?",
        [token],
    )?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_personal_words_and_backs_up_unscoped_words() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("legacy.sqlite3");
        let legacy = Connection::open(&path)?;
        legacy.execute_batch("
            CREATE TABLE words(id INTEGER PRIMARY KEY, hanzi TEXT, pinyin TEXT, translation TEXT);
            INSERT INTO words(hanzi,pinyin,translation) VALUES ('旧','jiù','old shared');
            CREATE TABLE dictionaries(id INTEGER PRIMARY KEY,name TEXT NOT NULL,kind TEXT NOT NULL,owner_id INTEGER,created_at INTEGER);
            INSERT INTO dictionaries VALUES (99,'Legacy','legacy',NULL,1);
            CREATE TABLE dictionary_members(dictionary_id INTEGER,telegram_id INTEGER,role TEXT,joined_at INTEGER);
            CREATE TABLE dictionary_words(id INTEGER PRIMARY KEY,dictionary_id INTEGER,hanzi TEXT,pinyin TEXT,translation TEXT,created_at INTEGER);
            INSERT INTO dictionary_words VALUES (1,99,'舊','jiù','legacy term',1);
            CREATE TABLE users(telegram_id INTEGER PRIMARY KEY,username TEXT,first_name TEXT,last_name TEXT,created_at INTEGER,last_seen INTEGER);
            INSERT INTO users VALUES (77,'u','User','',1,1);
            CREATE TABLE user_words(id INTEGER PRIMARY KEY,telegram_id INTEGER,hanzi TEXT,pinyin TEXT,translation TEXT,created_at INTEGER);
            INSERT INTO user_words VALUES (1,77,'你好','nǐ hǎo','hello',1);
        ")?;
        drop(legacy);
        for _ in 0..2 {
            let store = Store::open(path.clone())?;
            let db = store.connect()?;
            assert_eq!(
                rows(&db, "SELECT hanzi FROM dictionary_words", [])?,
                vec![json!({"hanzi":"你好"})]
            );
            assert_eq!(role(&db, selected(&db, 77)?, 77)?.as_deref(), Some("owner"));
            assert!(rows(&db, "SELECT hanzi FROM words", [])?.is_empty());
        }
        let backup_path = dir.path().join("legacy.sqlite3.pre-dictionary-v1.sqlite3");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&backup_path)?.permissions().mode() & 0o777,
                0o600
            );
        }
        let backup = Connection::open(backup_path)?;
        assert_eq!(
            rows(&backup, "SELECT hanzi FROM words", [])?[0]["hanzi"],
            "旧"
        );
        assert_eq!(
            rows(&backup, "SELECT hanzi FROM dictionary_words", [])?[0]["hanzi"],
            "舊"
        );
        Ok(())
    }

    #[test]
    fn confirmation_requires_the_original_active_scope_and_is_idempotent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path().join("db"))?;
        store.write(|db| {
            let personal = personal(db,7)?;
            let shared = create_dictionary(db,7,"Study","shared")?;
            link_channel(db,-100,"Channel",shared)?;
            let words = json!([["你好","nǐ hǎo","hello"]]).to_string();
            db.execute("INSERT INTO imports(token,dictionary_id,scope_type,scope_id,words) VALUES ('photo',?,'channel',-100,?)",params![shared,words])?;
            db.execute("INSERT INTO imports(token,dictionary_id,scope_type,scope_id,words,created_at) VALUES ('old',?,'user',7,?,unixepoch()-901)",params![personal,words])?;
            assert_eq!(confirm_import(db,"photo","channel",-101)?,0);
            assert_eq!(confirm_import(db,"old","user",7)?,0);
            link_channel(db,-100,"Channel",personal)?;
            assert_eq!(confirm_import(db,"photo","channel",-100)?,0);
            link_channel(db,-100,"Channel",shared)?;
            assert_eq!(confirm_import(db,"photo","channel",-100)?,1);
            assert_eq!(confirm_import(db,"photo","channel",-100)?,0);
            assert!(self::words(db,personal,None)?.is_empty());
            assert_eq!(self::words(db,shared,None)?.len(),1);
            Ok(())
        })
    }
}
