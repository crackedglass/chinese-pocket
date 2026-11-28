mod api;
mod bot;
mod media;
mod store;
mod telegram;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{TryRngCore, rngs::OsRng};
use std::{env, path::PathBuf};
use store::Store;

fn random_code<const N: usize>() -> String {
    let mut bytes = [0; N];
    OsRng.try_fill_bytes(&mut bytes).expect("OS random source");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn telegram_token() -> String {
    env::var("TELEGRAM_BOT_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
        .or_else(|| {
            let path = env::var("BOT_ENV_FILE")
                .unwrap_or_else(|_| "/home/ilya/Projects/telegram-chinese-bot/.env".into());
            let values: std::collections::HashMap<_, _> = dotenvy::from_path_iter(path)
                .ok()?
                .filter_map(Result::ok)
                .collect();
            ["TELEGRAM_BOT_TOKEN", "TELEGRAM_TOKEN"]
                .into_iter()
                .find_map(|key| values.get(key).filter(|v| !v.is_empty()).cloned())
        })
        .unwrap_or_default()
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "web".into());
    if command == "healthcheck" {
        let port = env::var("PORT").unwrap_or_else(|_| "8000".into());
        reqwest::get(format!("http://127.0.0.1:{port}/healthz"))
            .await?
            .error_for_status()?;
        return Ok(());
    }
    let path = env::var("BOT_DB_PATH").unwrap_or_else(|_| "data/vocabulary.sqlite3".into());
    let store = Store::open(path.into())?;
    match command.as_str() {
        "web" => {
            let static_dir = env::var_os("FRONTEND_DIST")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("frontend/dist"));
            let listener = tokio::net::TcpListener::bind(format!(
                "0.0.0.0:{}",
                env::var("PORT").unwrap_or_else(|_| "8000".into())
            ))
            .await?;
            println!("Listening on {}", listener.local_addr()?);
            axum::serve(
                listener,
                api::router(
                    store,
                    telegram_token(),
                    env::var("APP_SECRET").unwrap_or_default(),
                    static_dir,
                ),
            )
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
        }
        "bot" => {
            let token = telegram_token();
            ensure!(
                token.split_once(':').is_some_and(|(id, key)| !id.is_empty()
                    && id.bytes().all(|c| c.is_ascii_digit())
                    && !key.is_empty()
                    && key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')),
                "Задайте корректный TELEGRAM_BOT_TOKEN."
            );
            let allowed = env::var("BOT_ALLOWED_USER_IDS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::parse::<i64>)
                .collect::<Result<_, _>>()
                .context("Invalid BOT_ALLOWED_USER_IDS")?;
            bot::Bot::new(telegram::Telegram::new(token), store, allowed)
                .run()
                .await?;
        }
        "import-words" => {
            let id = args
                .next()
                .context("Expected a Telegram user ID")?
                .parse()?;
            let source = args.next().context("Expected a JSON vocabulary file")?;
            let words: Vec<store::Word> = serde_json::from_reader(std::fs::File::open(source)?)?;
            let (dictionary, count) = store.write(|db| {
                let dictionary = store::personal(db, id)?;
                Ok((dictionary, store::add_words(db, dictionary, &words)?))
            })?;
            println!("personal_dictionary_id={dictionary}, inserted={count}");
        }
        _ => bail!("Usage: chinese-pocket [web|bot|healthcheck|import-words USER_ID FILE]"),
    }
    Ok(())
}
