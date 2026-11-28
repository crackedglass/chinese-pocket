use crate::{
    Store, media, random_code,
    store::{self, Word},
    telegram::{Error as TelegramError, Telegram},
};
use anyhow::{Context, Result};
use chrono::{NaiveTime, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};
use unicode_normalization::UnicodeNormalization;

const TAG: &str = "#слово";
const WORD_FORMAT: &str = "你好 | nǐ hǎo | привет";
const COMMANDS: &[(&str, &str)] = &[
    ("start", "Меню"),
    ("help", "Справка"),
    ("add", "Добавить слова"),
    ("list", "Словарь"),
    ("schedule", "Расписание"),
    ("subscribe", "Включить рассылку"),
    ("unsubscribe", "Выключить рассылку"),
    ("cancel", "Отменить ввод"),
    ("confirm", "Подтвердить импорт"),
    ("channel_on", "Включить канал"),
    ("channel_off", "Выключить канал"),
];

pub struct Bot {
    api: Telegram,
    store: Store,
    allowed: HashSet<i64>,
}

impl Bot {
    pub fn new(api: Telegram, store: Store, allowed: HashSet<i64>) -> Self {
        Self {
            api,
            store,
            allowed,
        }
    }

    async fn send(&self, chat: i64, text: &str) -> Result<()> {
        self.api
            .call("sendMessage", json!({"chat_id":chat,"text":text}))
            .await?;
        Ok(())
    }

    pub async fn run(&self) -> Result<()> {
        let mut offset: i64 = setting(&self.store.connect()?, "offset", "0")?.parse()?;
        let mut registered = false;
        loop {
            let tick = async {
                if !registered {
                    self.register().await?;
                    registered = true;
                }
                self.store.connect()?.execute("UPDATE imports SET status='rejected' WHERE status='pending' AND created_at<unixepoch()-900", [])?;
                self.review().await?;
                let updates = self.api.call("getUpdates", json!({"offset":offset,"timeout":10,
                    "allowed_updates":["message","channel_post","my_chat_member"]})).await?;
                for update in updates.as_array().context("Invalid Telegram updates")? {
                    if let Err(error) = self.update(update).await
                        && !error.downcast_ref::<TelegramError>().is_some_and(|error| matches!(error.code,400|403)) {
                        return Err(error);
                    }
                    offset = id(&update["update_id"])? + 1;
                    self.store.connect()?.execute("REPLACE INTO settings VALUES ('offset',?)",[offset.to_string()])?;
                    self.review().await?;
                }
                Ok::<_,anyhow::Error>(())
            }.await;
            if let Err(error) = tick {
                let Some(telegram) = error.downcast_ref::<TelegramError>() else {
                    return Err(error);
                };
                if matches!(telegram.code, 401 | 404 | 409) {
                    return Err(error);
                }
                eprintln!("{telegram}");
                tokio::time::sleep(Duration::from_secs(telegram.retry_after.max(3))).await;
            }
        }
    }

    async fn register(&self) -> Result<()> {
        let commands = |private: bool| {
            COMMANDS
                .iter()
                .filter(|(name, _)| private || !name.starts_with("channel_"))
                .map(|(name, label)| json!({"command":name,"description":label}))
                .collect::<Vec<_>>()
        };
        self.api
            .call("setMyCommands", json!({"commands":commands(false)}))
            .await?;
        self.api
            .call(
                "setMyCommands",
                json!({"scope":{"type":"all_private_chats"},"commands":commands(true)}),
            )
            .await?;
        self.api
            .call(
                "setMyCommands",
                json!({"scope":{"type":"all_group_chats"},"commands":[]}),
            )
            .await?;
        Ok(())
    }

    async fn update(&self, update: &Value) -> Result<()> {
        if let Some(member) = update.get("my_chat_member") {
            let chat = &member["chat"];
            if chat["type"] == "channel" {
                self.store.connect()?.execute(
                    "INSERT INTO channel_links(channel_id,title,enabled) VALUES (?,?,0)
                    ON CONFLICT(channel_id) DO UPDATE SET title=excluded.title,
                    enabled=CASE WHEN ? AND dictionary_id IS NOT NULL THEN enabled ELSE 0 END",
                    params![
                        id(&chat["id"])?,
                        text(&chat["title"]),
                        member["new_chat_member"]["status"] == "administrator"
                    ],
                )?;
            }
        } else if let Some(post) = update.get("channel_post") {
            let channel = id(&post["chat"]["id"])?;
            let linked = store::enabled_dictionary(&self.store.connect()?, channel)?;
            if let Some(dictionary) = linked {
                let content = text(&post["text"]).trim();
                if last_photo(post).is_some() && caption_tail(text(&post["caption"])).is_some() {
                    self.photo(channel, post, "channel").await?;
                } else if content.starts_with("/channel_off") {
                    if let Some(actor) = post["sender_chat"]["id"].as_i64() {
                        let admins = self
                            .api
                            .call("getChatAdministrators", json!({"chat_id":channel}))
                            .await
                            .unwrap_or(Value::Null);
                        if admins.as_array().is_some_and(|admins| {
                            admins.iter().any(|admin| admin["user"]["id"] == actor)
                        }) {
                            self.unlink(channel)?;
                        }
                    }
                } else if content == "/review" {
                    self.channel_review(
                        channel,
                        dictionary,
                        &self.local_now()?.0.date_naive().to_string(),
                    )
                    .await?;
                }
            }
        } else if let Some(message) = update.get("message") {
            self.message(message).await?;
        }
        Ok(())
    }

    async fn message(&self, message: &Value) -> Result<()> {
        let chat = id(&message["chat"]["id"])?;
        let content = text(&message["text"]).trim();
        if message["chat"]["type"] != "private" {
            if last_photo(message).is_some()
                && store::enabled_dictionary(&self.store.connect()?, chat)?.is_some()
            {
                self.photo(chat, message, "channel").await?;
            } else if matches!(content, "/channel_on" | "/channel_off") {
                self.send(
                    chat,
                    "Настройку канала нужно выполнить в личном чате: /channel_on -1001234567890",
                )
                .await?;
            }
            return Ok(());
        }
        if !self.allowed.is_empty()
            && !message["from"]["id"]
                .as_i64()
                .is_some_and(|id| self.allowed.contains(&id))
        {
            return self.send(chat, "Доступ к этому боту ограничен.").await;
        }
        if last_photo(message).is_some() {
            return self.photo(chat, message, "user").await;
        }
        if let Some(file) = message["voice"]["file_id"].as_str() {
            return self.voice(chat, file).await;
        }
        if content.is_empty() {
            return Ok(());
        }
        let (head, arg) = content
            .split_once(char::is_whitespace)
            .unwrap_or((content, ""));
        let command = head
            .strip_prefix('/')
            .map(|head| head.split('@').next().unwrap_or_default())
            .or_else(|| {
                COMMANDS
                    .iter()
                    .find(|(_, label)| *label == content)
                    .map(|(name, _)| *name)
            });
        let arg = arg.trim_start();
        if command.is_none() {
            let mode = self
                .store
                .connect()?
                .query_row("SELECT mode FROM chats WHERE id=?", [chat], |r| {
                    r.get::<_, Option<String>>(0)
                })
                .optional()?
                .flatten();
            return match mode.as_deref() {
                Some("add") => self.add(chat, content).await,
                Some("schedule") => self.schedule(chat, content).await,
                _ => self.send(chat, "Откройте меню командой /start.").await,
            };
        }
        match command.unwrap_or_default() {
            "start" | "help" => self.start(chat).await,
            "confirm" => self.resolve_import(chat, arg, true).await,
            "cancel" => self.resolve_import(chat, arg, false).await,
            "channel_on" => self.toggle_channel(chat, arg, true).await,
            "channel_off" => self.toggle_channel(chat, arg, false).await,
            "list" => self.list(chat, arg).await,
            "subscribe" | "unsubscribe" => {
                let enabled = command == Some("subscribe");
                self.subscribe(chat, enabled)?;
                self.send(
                    chat,
                    if enabled {
                        "Рассылка включена для этого чата."
                    } else {
                        "Рассылка выключена для этого чата."
                    },
                )
                .await
            }
            "add" => self.add(chat, arg).await,
            "schedule" => self.schedule(chat, arg).await,
            _ => self.send(chat, "Откройте меню командой /start.").await,
        }
    }

    async fn start(&self, chat: i64) -> Result<()> {
        self.mode(chat, None)?;
        self.api.call("sendMessage",json!({"chat_id":chat,
            "text":"Фото списка слов: отправьте с подписью #слово. Проверьте распознанные строки и подтвердите импорт командой /confirm <код>. Для канала: добавьте бота администратором, в Mini App подключите канал к словарю и отправляйте фото с подписью #слово. Подтверждение импорта выполните в личном чате: /confirm <код>.",
            "reply_markup":{"resize_keyboard":true,"keyboard":[[{"text":"Добавить слова"},{"text":"Словарь"}],
                [{"text":"Расписание"}],[{"text":"Включить рассылку"},{"text":"Выключить рассылку"}]]}})).await?;
        Ok(())
    }

    fn mode(&self, chat: i64, mode: Option<&str>) -> Result<()> {
        self.store.connect()?.execute("INSERT INTO chats(id,mode) VALUES (?,?) ON CONFLICT(id) DO UPDATE SET mode=excluded.mode",params![chat,mode])?;
        Ok(())
    }

    fn subscribe(&self, chat: i64, enabled: bool) -> Result<()> {
        self.store.connect()?.execute("INSERT INTO chats(id,subscribed) VALUES (?,?) ON CONFLICT(id) DO UPDATE SET subscribed=excluded.subscribed",params![chat,enabled])?;
        Ok(())
    }

    async fn add(&self, chat: i64, content: &str) -> Result<()> {
        self.mode(chat, Some("add"))?;
        if content.is_empty() {
            return self
                .send(
                    chat,
                    &format!("Пришлите до 10 строк, по одному слову на строку:\n{WORD_FORMAT}"),
                )
                .await;
        }
        let words = match parse_words(content) {
            Ok(words) => words,
            Err(error) => return self.send(chat, &error).await,
        };
        let count = self
            .store
            .write(|db| store::add_words(db, store::personal(db, chat)?, &words))?;
        self.mode(chat, None)?;
        self.send(
            chat,
            &format!("Добавлено слов: {count}. Точные дубликаты пропущены."),
        )
        .await
    }

    async fn list(&self, chat: i64, arg: &str) -> Result<()> {
        let page = if arg.is_empty() {
            Some(1)
        } else if arg.len() <= 9 && !arg.starts_with('0') && arg.bytes().all(|c| c.is_ascii_digit())
        {
            arg.parse().ok()
        } else {
            None
        };
        let Some(page) = page else {
            return self
                .send(chat, "Укажите номер страницы, например /list 2.")
                .await;
        };
        let words = self.store.write(|db| {
            store::personal(db, chat)?;
            store::words(db, store::selected(db, chat)?, Some(page))
        })?;
        if words.is_empty() {
            return self.send(chat, "В выбранном словаре пока нет слов.").await;
        }
        let words = format_rows(&words);
        self.send(chat, &utf16_prefix(&words, 4000)).await
    }

    async fn schedule(&self, chat: i64, content: &str) -> Result<()> {
        self.mode(chat, Some("schedule"))?;
        if content.is_empty() {
            let (clock, zone) = self.schedule_settings()?;
            return self.send(chat,&format!("Общее расписание: {clock} {zone}.\nПришлите новое время и часовой пояс, например 09:00 Europe/Moscow.")).await;
        }
        let parts: Vec<_> = content.split_whitespace().collect();
        let [clock, zone] = parts.as_slice() else {
            return self
                .send(
                    chat,
                    "Формат: ЧЧ:ММ Часовой_пояс. Пример: 09:00 Europe/Moscow",
                )
                .await;
        };
        if clock.len() != 5
            || clock.as_bytes()[2] != b':'
            || !clock
                .bytes()
                .enumerate()
                .all(|(i, b)| i == 2 || b.is_ascii_digit())
        {
            return self
                .send(
                    chat,
                    "Формат: ЧЧ:ММ Часовой_пояс. Пример: 09:00 Europe/Moscow",
                )
                .await;
        }
        if NaiveTime::parse_from_str(clock, "%H:%M").is_err() || zone.parse::<Tz>().is_err() {
            return self
                .send(
                    chat,
                    "Проверьте время и часовой пояс. Пример: 09:00 Europe/Moscow",
                )
                .await;
        }
        self.store.write(|db| {
            db.execute("UPDATE settings SET value=? WHERE key='time'", [clock])?;
            db.execute("UPDATE settings SET value=? WHERE key='zone'", [zone])?;
            Ok(())
        })?;
        self.mode(chat, None)?;
        self.send(
            chat,
            &format!("Общее расписание сохранено: {clock} {zone}."),
        )
        .await
    }

    async fn toggle_channel(&self, chat: i64, arg: &str, enable: bool) -> Result<()> {
        let (channel, dictionary) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
        let Ok(channel) = channel.parse::<i64>() else {
            return self
                .send(
                    chat,
                    "Укажите ID канала и словаря: /channel_on -1001234567890 42",
                )
                .await;
        };
        if !self.api.admin(channel, chat).await {
            return self
                .send(
                    chat,
                    "Настройку канала может изменить только его администратор.",
                )
                .await;
        }
        if !enable {
            self.unlink(channel)?;
            return self.send(chat, "Канал отключён.").await;
        }
        let dictionary = dictionary.trim().parse::<i64>().ok();
        let owner = |db: &Connection| -> Result<Option<i64>> {
            if let Some(dictionary) = dictionary
                && store::role(db, dictionary, chat)?.as_deref() == Some("owner")
            {
                return Ok(Some(dictionary));
            }
            Ok(None)
        };
        if owner(&self.store.connect()?)?.is_none() {
            return self
                .send(
                    chat,
                    "Укажите ID словаря, которым вы владеете: /channel_on -1001234567890 42",
                )
                .await;
        }
        let bot = self.api.call("getMe", json!({})).await?;
        if !self.api.admin(channel, id(&bot["id"])?).await {
            return self
                .send(
                    chat,
                    "Добавьте бота администратором канала и повторите команду.",
                )
                .await;
        }
        let info = self.api.call("getChat", json!({"chat_id":channel})).await?;
        self.store.write(|db| {
            let dictionary = owner(db)?.context("Dictionary owner changed")?;
            store::link_channel(db, channel, text(&info["title"]), dictionary)
        })?;
        self.send(chat, "Канал подключён к словарю.").await
    }

    fn unlink(&self, channel: i64) -> Result<()> {
        self.store.connect()?.execute(
            "UPDATE channel_links SET enabled=0 WHERE channel_id=?",
            [channel],
        )?;
        Ok(())
    }

    async fn photo(&self, chat: i64, message: &Value, scope: &str) -> Result<()> {
        let Some(tail) = caption_tail(text(&message["caption"]).trim()) else {
            return self.send(chat, "Добавьте к фото подпись #слово.").await;
        };
        if !tail.is_empty() && !tail.starts_with('|') {
            return self
                .send(chat, "Подпись: #слово или #слово | nǐ hǎo | привет")
                .await;
        }
        let photo = last_photo(message).context("Missing photo")?;
        let ocr =
            async { media::recognize(&self.api.download(photo, 10 * 1024 * 1024).await?).await }
                .await;
        let Ok(raw) = ocr else {
            return self
                .send(
                    chat,
                    "Не удалось распознать фото. Попробуйте снова или добавьте слова через /add.",
                )
                .await;
        };
        if raw.is_empty() {
            return self
                .send(
                    chat,
                    "Текст на фото не найден. Попробуйте более чёткое фото или /add.",
                )
                .await;
        }
        let Ok(words) = parse_ocr(&raw, tail) else {
            return self
                .send(
                    chat,
                    &format!("Не удалось найти строки в формате: {WORD_FORMAT}"),
                )
                .await;
        };
        let token = random_code::<8>();
        let saved = self.store.write(|db| {
            let dictionary = if scope == "user" { Some(store::personal(db,chat)?) } else { store::enabled_dictionary(db,chat)? };
            let Some(dictionary) = dictionary else { return Ok(false) };
            db.execute("INSERT INTO imports(token,dictionary_id,scope_type,scope_id,words) VALUES (?,?,?,?,?)",
                params![token,dictionary,scope,chat,serde_json::to_string(&words)?])?;
            Ok(true)
        })?;
        if !saved {
            return Ok(());
        }
        let preview = utf16_prefix(
            &words
                .iter()
                .map(|word| word.join(" | "))
                .collect::<Vec<_>>()
                .join("\n"),
            3400,
        );
        self.send(chat,&format!("Распознано:\n{preview}\n\nПодтвердите импорт: /confirm {token}\nИли отмените: /cancel {token}")).await
    }

    async fn voice(&self, chat: i64, file: &str) -> Result<()> {
        let transcript =
            async { media::transcribe(&self.api.download(file, 20 * 1024 * 1024).await?).await }
                .await;
        match transcript {
            Ok(text) if text.is_empty() => {
                self.send(chat, "В голосовом сообщении не удалось разобрать речь.")
                    .await
            }
            Ok(text) => {
                self.send(
                    chat,
                    &format!("Транскрипция:\n{}", utf16_prefix(&text, 4000)),
                )
                .await
            }
            Err(error) => {
                eprintln!("Speech recognition: {error}");
                self.send(
                    chat,
                    "Не удалось расшифровать голосовое сообщение. Попробуйте ещё раз.",
                )
                .await
            }
        }
    }

    async fn resolve_import(&self, chat: i64, token: &str, confirm: bool) -> Result<()> {
        let pending = self
            .store
            .connect()?
            .query_row(
                "SELECT scope_type,scope_id FROM imports WHERE token=?",
                [token],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        let mut count = 0;
        if let Some((scope, id)) = pending {
            let authorized = match scope.as_str() {
                "user" => id == chat,
                "channel" => self.api.admin(id, chat).await,
                _ => false,
            };
            if authorized {
                count = self.store.write(|db| {
                    if confirm { return store::confirm_import(db,token,&scope,id); }
                    db.execute("UPDATE imports SET status='rejected' WHERE token=? AND scope_type=? AND scope_id=? AND status='pending'",
                        params![token,scope,id])?;
                    Ok(0)
                })?;
            }
        }
        self.mode(chat, None)?;
        let response = if !confirm {
            "Ввод отменён.".to_owned()
        } else if count == 0 {
            "Импорт не найден, устарел или уже подтверждён.".to_owned()
        } else {
            format!("Импортировано слов: {count}.")
        };
        self.send(chat, &response).await
    }

    fn schedule_settings(&self) -> Result<(String, String)> {
        let db = self.store.connect()?;
        Ok((setting(&db, "time", "09:00")?, setting(&db, "zone", "UTC")?))
    }

    fn local_now(&self) -> Result<(chrono::DateTime<Tz>, NaiveTime)> {
        let (clock, zone) = self.schedule_settings()?;
        Ok((
            Utc::now().with_timezone(&zone.parse()?),
            NaiveTime::parse_from_str(&clock, "%H:%M")?,
        ))
    }

    async fn review(&self) -> Result<()> {
        let (local, clock) = self.local_now()?;
        if local.time() < clock {
            return Ok(());
        }
        let day = local.date_naive().to_string();
        let chats = due(
            &self.store.connect()?,
            "SELECT id FROM chats WHERE subscribed=1 AND last_review IS NOT ? ORDER BY id",
            &day,
        )?;
        for chat in chats
            .into_iter()
            .filter(|chat| self.allowed.is_empty() || self.allowed.contains(chat))
        {
            let words = self.store.write(|db| {
                store::personal(db, chat)?;
                store::words(db, store::selected(db, chat)?, None)
            })?;
            if words.is_empty() {
                continue;
            }
            match self
                .send(
                    chat,
                    &format!("Повторение на сегодня\n\n{}", format_rows(&words)),
                )
                .await
            {
                Ok(()) => {
                    self.store.connect()?.execute(
                        "UPDATE chats SET last_review=? WHERE id=?",
                        params![day, chat],
                    )?;
                }
                Err(error) => match error.downcast_ref::<TelegramError>().map(|e| e.code) {
                    Some(403) => self.subscribe(chat, false)?,
                    Some(429) => return Err(error),
                    _ => eprintln!("Рассылка: {error}"),
                },
            }
        }
        let channels = due(
            &self.store.connect()?,
            "SELECT channel_id FROM channel_links WHERE enabled=1 AND last_review IS NOT ?",
            &day,
        )?;
        for channel in channels {
            if let Some(dictionary) = store::enabled_dictionary(&self.store.connect()?, channel)?
                && let Err(error) = self.channel_review(channel, dictionary, &day).await
            {
                eprintln!("Канал {channel}: {error}");
            }
        }
        Ok(())
    }

    async fn channel_review(&self, channel: i64, dictionary: i64, day: &str) -> Result<()> {
        let words = store::words(&self.store.connect()?, dictionary, None)?;
        if !words.is_empty() {
            self.send(
                channel,
                &format!("Повторение на сегодня\n\n{}", format_rows(&words)),
            )
            .await?;
            self.store.connect()?.execute(
                "UPDATE channel_links SET last_review=? WHERE channel_id=? AND dictionary_id=?",
                params![day, channel, dictionary],
            )?;
        }
        Ok(())
    }
}

fn due(db: &Connection, sql: &str, day: &str) -> Result<Vec<i64>> {
    Ok(db
        .prepare(sql)?
        .query_map([day], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn setting(db: &Connection, key: &str, default: &str) -> Result<String> {
    Ok(db
        .query_row("SELECT value FROM settings WHERE key=?", [key], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_else(|| default.to_owned()))
}

fn id(value: &Value) -> Result<i64> {
    value.as_i64().context("Missing Telegram ID")
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn last_photo(message: &Value) -> Option<&str> {
    message["photo"].as_array()?.last()?["file_id"].as_str()
}

fn caption_tail(caption: &str) -> Option<&str> {
    let prefix = caption.get(..TAG.len())?;
    let tail = &caption[TAG.len()..];
    (prefix.to_lowercase() == TAG
        && (tail.is_empty() || tail.starts_with('|') || tail.starts_with(char::is_whitespace)))
    .then(|| tail.trim())
}

fn is_hanzi(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| matches!(ch,'\u{3400}'..='\u{4dbf}'|'\u{4e00}'..='\u{9fff}'|'\u{f900}'..='\u{faff}'|'\u{20000}'..='\u{323af}'))
}

fn parse_words(input: &str) -> std::result::Result<Vec<Word>, String> {
    let lines: Vec<_> = input
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if !(1..=10).contains(&lines.len()) {
        return Err("Отправьте от 1 до 10 строк.".into());
    }
    lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let format_error = || format!("Строка {}: ожидается формат {WORD_FORMAT}", i + 1);
            let word: Word = line
                .split('|')
                .map(|part| part.trim().nfc().collect())
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| format_error())?;
            if !is_hanzi(&word[0])
                || word
                    .iter()
                    .zip([40, 80, 150])
                    .any(|(part, limit)| part.is_empty() || part.chars().count() > limit)
            {
                return Err(format_error());
            }
            Ok(word)
        })
        .collect()
}

fn parse_ocr(raw: &str, tail: &str) -> std::result::Result<Vec<Word>, String> {
    let raw = raw.replace('｜', "|");
    let mut lines: Vec<_> = raw
        .lines()
        .map(|line| {
            let (first, rest) = line.split_once('|').unwrap_or((line, ""));
            let compact: String = first.split_whitespace().collect();
            if !is_hanzi(&compact) {
                return line.to_owned();
            }
            if line.contains('|') {
                format!("{compact}|{rest}")
            } else {
                compact
            }
        })
        .collect();
    if let [line] = lines.as_mut_slice()
        && is_hanzi(line)
    {
        line.push_str(tail);
    }
    parse_words(&lines.join("\n"))
}

fn format_rows(words: &[Value]) -> String {
    words
        .iter()
        .map(|word| {
            ["hanzi", "pinyin", "translation"]
                .map(|key| text(&word[key]))
                .join(" | ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn utf16_prefix(value: &str, limit: usize) -> String {
    let mut units = 0;
    value
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= limit
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        body::Bytes,
        extract::Path,
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};

    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/vocabulary-2-rows.png");

    #[test]
    fn parses_ocr_spacing_separators_and_caption_metadata() {
        assert_eq!(
            caption_tail("#СЛОВО | nǐ hǎo | привет"),
            Some("| nǐ hǎo | привет")
        );
        assert_eq!(caption_tail("#словосочетание"), None);
        assert_eq!(
            parse_ocr("你 好 ｜ ni hao | hello\n学 校 | xuexiao | school", "")
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            parse_ocr("你 好", "| nǐ hǎo | привет").unwrap()[0][0],
            "你好"
        );
        assert!(parse_ocr("", "").is_err());
        assert!(parse_ocr("你好 | pinyin", "").is_err());
    }

    #[tokio::test]
    async fn telegram_commands_and_channel_review_respect_scope() -> Result<()> {
        use crate::telegram::test_server;
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let remote = Router::new()
            .route("/bot1:test/{method}", post(move |Path(method): Path<String>, Json(payload): Json<Value>| {
                let log = log.clone();
                async move {
                    let result = match method.as_str() {
                        "sendMessage" => { log.lock().unwrap().push(payload); json!({}) }
                        "getChatMember" => json!({"status":if matches!(payload["user_id"].as_i64(),Some(7|999)) {"administrator"} else {"member"}}),
                        "getMe" => json!({"id":999}),
                        "getChat" => json!({"title":"Study"}),
                        "getFile" => json!({"file_size":10*1024*1024+1,"file_path":"photo.jpg"}),
                        _ => panic!("Unexpected Telegram method {method}"),
                    };
                    Json(json!({"ok":true,"result":result}))
                }
            }));
        let (telegram, server) = test_server(remote).await;
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path().join("db"))?;
        let dictionary = store.write(|db| {
            let dictionary = store::create_dictionary(db, 7, "Study", "shared")?;
            store::add_words(
                db,
                dictionary,
                &parse_words("学校 | xuexiao | school").unwrap(),
            )?;
            Ok(dictionary)
        })?;
        let bot = Bot::new(telegram, store.clone(), HashSet::new());
        let message = |chat: i64, text: &str| json!({"message":{"chat":{"id":chat,"type":"private"},"from":{"id":chat},"text":text}});
        let member = |status: &str| json!({"my_chat_member":{"chat":{"id":-300,"type":"channel","title":"Study"},"new_chat_member":{"status":status}}});
        let post =
            |text: &str| json!({"channel_post":{"chat":{"id":-300,"type":"channel"},"text":text}});
        bot.update(&message(7, "/start")).await?;
        assert!(sent.lock().unwrap().last().unwrap()["reply_markup"]["keyboard"].is_array());
        bot.update(&message(7, "/add")).await?;
        bot.update(&message(7, "你好 | ni hao | hello")).await?;
        bot.update(&member("administrator")).await?;
        bot.update(&post("/review")).await?;
        assert_eq!(sent.lock().unwrap().len(), 3);
        bot.update(&message(8, &format!("/channel_on -300 {dictionary}")))
            .await?;
        assert_eq!(store::enabled_dictionary(&store.connect()?, -300)?, None);
        bot.update(&message(7, &format!("/channel_on -300 {dictionary}")))
            .await?;
        assert_eq!(
            store::enabled_dictionary(&store.connect()?, -300)?,
            Some(dictionary)
        );
        bot.update(&post("/review")).await?;
        assert_eq!(
            sent.lock().unwrap().last().unwrap()["text"],
            "Повторение на сегодня\n\n学校 | xuexiao | school"
        );
        let before = sent.lock().unwrap().len();
        bot.update(&json!({"channel_post":{"chat":{"id":-300,"type":"channel"},"photo":[{"file_id":"large"}]}})).await?;
        assert_eq!(sent.lock().unwrap().len(), before);
        bot.update(&json!({"channel_post":{"chat":{"id":-300,"type":"channel"},"caption":"#слово","photo":[{"file_id":"large"}]}})).await?;
        assert!(
            text(&sent.lock().unwrap().last().unwrap()["text"])
                .contains("Не удалось распознать фото")
        );
        assert!(store::rows(&store.connect()?, "SELECT token FROM imports", [])?.is_empty());
        assert_eq!(sent.lock().unwrap().len(), before + 1);
        bot.update(&member("left")).await?;
        bot.update(&member("administrator")).await?;
        assert_eq!(store::enabled_dictionary(&store.connect()?, -300)?, None);
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn tesseract_photo_requires_confirmation() -> Result<()> {
        use crate::telegram::test_server;
        let binary = std::env::var("BOT_OCR_BIN").unwrap_or_else(|_| "tesseract".into());
        if std::process::Command::new(binary)
            .arg("--version")
            .output()
            .is_err()
            && std::env::var_os("REQUIRE_OCR_TEST").is_none()
        {
            eprintln!("Skipping OCR integration test. Tesseract is unavailable.");
            return Ok(());
        }
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let remote = Router::new()
            .route("/bot1:test/{method}",post(move |Path(method): Path<String>, Json(payload): Json<Value>| {
                let log = log.clone();
                async move {
                    let result = match method.as_str() {
                        "sendMessage" => { log.lock().unwrap().push(payload); json!({}) }
                        "getFile" => json!({"file_size":FIXTURE.len(),"file_path":"photos/fixture.png"}),
                        _ => panic!("Unexpected Telegram method {method}"),
                    };
                    Json(json!({"ok":true,"result":result}))
                }
            }))
            .route("/file/bot1:test/photos/fixture.png",get(|| async { Bytes::from_static(FIXTURE) }));
        let (telegram, server) = test_server(remote).await;
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path().join("db"))?;
        let bot = Bot::new(telegram, store.clone(), HashSet::new());
        bot.update(&json!({"message":{"chat":{"id":51,"type":"private"},"caption":"#слово","photo":[{"file_id":"fixture"}]}})).await?;
        let preview = sent.lock().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        let token = preview
            .split_once("/confirm ")
            .map(|(_, tail)| tail.lines().next().unwrap())
            .unwrap_or_else(|| panic!("{preview}"));
        assert!(
            store::words(
                &store.connect()?,
                store::selected(&store.connect()?, 51)?,
                None
            )?
            .is_empty()
        );
        for chat in [52, 51, 51] {
            bot.update(&json!({"message":{"chat":{"id":chat,"type":"private"},"text":format!("/confirm {token}")}})).await?;
        }
        let results = sent.lock().unwrap();
        assert_eq!(results[2]["text"], "Импортировано слов: 2.");
        assert!(text(&results[1]["text"]).contains("Импорт не найден"));
        assert!(text(&results[3]["text"]).contains("Импорт не найден"));
        server.abort();
        Ok(())
    }
}
