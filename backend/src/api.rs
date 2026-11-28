use crate::{Store, random_code, store, telegram::Telegram};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use hmac::{Hmac, Mac};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{collections::BTreeMap, path::PathBuf};
use tower_http::services::ServeDir;

#[derive(Clone)]
struct App {
    store: Store,
    bot_token: String,
    telegram: Telegram,
    secret: String,
}

type Result<T> = std::result::Result<T, Error>;
type Output = Result<Json<Value>>;

struct Error(StatusCode, &'static str);

impl Error {
    fn bad(message: &'static str) -> Self {
        Self(StatusCode::BAD_REQUEST, message)
    }
    fn unauthorized(message: &'static str) -> Self {
        Self(StatusCode::UNAUTHORIZED, message)
    }
    fn forbidden(message: &'static str) -> Self {
        Self(StatusCode::FORBIDDEN, message)
    }
    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("{error}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "Ошибка сервера")
    }
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(error)
    }
}
impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::internal(error)
    }
}
impl From<crate::telegram::Error> for Error {
    fn from(_: crate::telegram::Error) -> Self {
        Self(StatusCode::BAD_GATEWAY, "Ошибка Telegram")
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}

impl App {
    async fn db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = store.connect()?;
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let output = work(&tx)?;
            tx.commit()?;
            Ok(output)
        })
        .await
        .map_err(Error::internal)?
    }

    fn telegram(&self) -> Result<Telegram> {
        if self.bot_token.is_empty() {
            return Err(Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Telegram bot is not configured",
            ));
        }
        Ok(self.telegram.clone())
    }
}

pub fn router(store: Store, bot_token: String, secret: String, static_dir: PathBuf) -> Router {
    let telegram = Telegram::new(bot_token.clone());
    with_app(
        App {
            store,
            bot_token,
            telegram,
            secret,
        },
        static_dir,
    )
}

fn with_app(app: App, static_dir: PathBuf) -> Router {
    let api = Router::new()
        .route("/auth", post(auth))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/dictionaries", get(dictionaries).post(create_dictionary))
        .route("/dictionaries/select", post(select_dictionary))
        .route("/dictionaries/invite", post(invite))
        .route("/dictionaries/redeem", post(redeem))
        .route("/dictionaries/{id}/members", get(members))
        .route("/dictionaries/members", delete(remove_member))
        .route("/channels", get(channels))
        .route("/channels/check", post(check_channel))
        .route("/channels/link", post(link_channel))
        .route("/channels/unlink", post(unlink_channel))
        .route("/words", get(words).post(add_word))
        .route("/review", get(review))
        .fallback(|| async { StatusCode::NOT_FOUND });
    Router::new()
        .nest("/api", api)
        .route("/healthz", get(health))
        .fallback_service(ServeDir::new(static_dir))
        .with_state(app)
}

struct User(i64, Value);

fn mac(key: &[u8], data: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(data.as_bytes());
    mac
}

fn verify(key: &[u8], data: &str, signature: &str) -> bool {
    hex::decode(signature).is_ok_and(|bytes| mac(key, data).verify_slice(&bytes).is_ok())
}

fn user(value: Value) -> Result<User> {
    let id = value["id"]
        .as_i64()
        .ok_or_else(|| Error::unauthorized("Invalid Telegram user"))?;
    Ok(User(id, value))
}

fn telegram_user(token: &str, init_data: &str) -> Result<User> {
    if token.is_empty() || init_data.is_empty() {
        return Err(Error::unauthorized("Telegram session is required"));
    }
    let mut fields: BTreeMap<_, _> = url::form_urlencoded::parse(init_data.as_bytes()).collect();
    let signature = fields.remove("hash").unwrap_or_default();
    let date: i64 = fields
        .get("auth_date")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let now = Utc::now().timestamp();
    if signature.is_empty() || date < now - 86400 || date > now + 60 {
        return Err(Error::unauthorized("Telegram session expired"));
    }
    let check = fields
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n");
    let secret = mac(b"WebAppData", token).finalize().into_bytes();
    if !verify(&secret, &check, &signature) {
        return Err(Error::unauthorized("Invalid Telegram signature"));
    }
    let value = fields
        .get("user")
        .and_then(|v| serde_json::from_str(v).ok())
        .unwrap_or(Value::Null);
    user(value)
}

fn unquote_cookie(value: &str) -> String {
    let Some(quoted) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut chars = quoted.chars().peekable();
    let mut result = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
        } else if let Some(next) = chars.next() {
            if matches!(next, '0'..='3')
                && chars.clone().take(2).count() == 2
                && chars.clone().take(2).all(|c| matches!(c, '0'..='7'))
            {
                let digits: String = std::iter::once(next)
                    .chain(chars.by_ref().take(2))
                    .collect();
                result.push(
                    u8::from_str_radix(&digits, 8)
                        .expect("three octal digits")
                        .into(),
                );
            } else {
                result.push(next);
            }
        }
    }
    result
}

impl FromRequestParts<App> for User {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self> {
        let session = parts
            .headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| std::str::from_utf8(value.as_bytes()).ok())
            .flat_map(|value| value.split(';'))
            .find_map(|cookie| cookie.trim().strip_prefix("session="))
            .filter(|_| !app.secret.is_empty())
            .ok_or_else(|| Error::unauthorized("Not authenticated"))?;
        let session = unquote_cookie(session);
        let expired = || Error::unauthorized("Session expired");
        let (raw, signature) = session.rsplit_once('.').ok_or_else(expired)?;
        if !verify(app.secret.as_bytes(), raw, signature) {
            return Err(expired());
        }
        let payload: Value = match URL_SAFE_NO_PAD.decode(raw) {
            Ok(bytes) => serde_json::from_slice(&bytes),
            Err(_) => serde_json::from_str(raw),
        }
        .map_err(|_| expired())?;
        if payload["exp"].as_f64().unwrap_or(0.0) < Utc::now().timestamp() as f64 {
            return Err(expired());
        }
        user(payload["user"].clone())
    }
}

#[derive(Deserialize)]
struct InitData {
    #[serde(rename = "initData", default)]
    init_data: String,
}

async fn auth(
    State(app): State<App>,
    Json(input): Json<InitData>,
) -> Result<(HeaderMap, Json<Value>)> {
    let User(id, value) = telegram_user(&app.bot_token, &input.init_data)?;
    if app.secret.is_empty() {
        return Err(Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "App secret is not configured",
        ));
    }
    let user = value.clone();
    app.db(move |db| {
        db.execute("INSERT INTO users(telegram_id,username,first_name,last_name,created_at,last_seen)
            VALUES (?,?,?,?,unixepoch(),unixepoch()) ON CONFLICT(telegram_id) DO UPDATE SET
            username=excluded.username,first_name=excluded.first_name,last_name=excluded.last_name,last_seen=excluded.last_seen",
            params![id,user["username"].as_str().unwrap_or(""),user["first_name"].as_str().unwrap_or(""),user["last_name"].as_str().unwrap_or("")])?;
        store::personal(db, id)?;
        Ok(())
    }).await?;
    let raw = URL_SAFE_NO_PAD
        .encode(json!({"user":value,"exp":Utc::now().timestamp()+604800}).to_string());
    let signature = hex::encode(mac(app.secret.as_bytes(), &raw).finalize().into_bytes());
    Ok((
        cookie(&format!("{raw}.{signature}"), 604800),
        Json(json!({"user":value})),
    ))
}

fn cookie(value: &str, age: u32) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let value = format!("session={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={age}");
    headers.insert(
        header::SET_COOKIE,
        value.parse().expect("valid cookie header"),
    );
    headers
}

async fn logout() -> (HeaderMap, Json<Value>) {
    (cookie("", 0), Json(json!({"ok":true})))
}

async fn health(State(app): State<App>) -> Output {
    app.db(|db| {
        db.query_row("SELECT 1 FROM app_migrations LIMIT 1", [], |_| Ok(()))?;
        Ok(Json(json!({"status":"ok"})))
    })
    .await
}

fn require_role(db: &Connection, dictionary: i64, user: i64, owner: bool) -> Result<()> {
    if store::role(db, dictionary, user)?.is_some_and(|role| !owner || role == "owner") {
        return Ok(());
    }
    Err(Error::forbidden("Нет доступа к словарю"))
}

fn dictionary_list(db: &Connection, id: i64) -> Result<Vec<Value>> {
    Ok(store::rows(
        db,
        "SELECT d.id,d.name,d.kind,m.role FROM dictionaries d
        JOIN dictionary_members m ON m.dictionary_id=d.id WHERE m.telegram_id=? ORDER BY d.id",
        [id],
    )?)
}

async fn me(State(app): State<App>, User(id, value): User) -> Output {
    app.db(move |db| {
        store::personal(db, id)?;
        let selected = store::selected(db, id)?;
        let total: i64 = db.query_row("SELECT COUNT(*) FROM dictionary_words WHERE dictionary_id=?", [selected], |r| r.get(0))?;
        Ok(Json(json!({"user":value,"total":total,"dictionary_id":selected,"dictionaries":dictionary_list(db,id)?})))
    }).await
}

async fn dictionaries(State(app): State<App>, User(id, _): User) -> Output {
    app.db(move |db| {
        store::personal(db, id)?;
        Ok(Json(
            json!({"selected":store::selected(db,id)?,"dictionaries":dictionary_list(db,id)?}),
        ))
    })
    .await
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

async fn create_dictionary(
    State(app): State<App>,
    User(id, _): User,
    Json(input): Json<Name>,
) -> Output {
    app.db(move |db| {
        let name = input.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return Err(Error::bad("Название должно быть от 1 до 80 символов"));
        }
        let dictionary = store::create_dictionary(db, id, name, "shared")?;
        Ok(Json(json!({"dictionary_id":dictionary,"name":name})))
    })
    .await
}

#[derive(Deserialize)]
struct Dictionary {
    dictionary_id: i64,
}

async fn select_dictionary(
    State(app): State<App>,
    User(id, _): User,
    Json(input): Json<Dictionary>,
) -> Output {
    app.db(move |db| {
        require_role(db, input.dictionary_id, id, false)?;
        db.execute(
            "UPDATE users SET selected_dictionary_id=? WHERE telegram_id=?",
            params![input.dictionary_id, id],
        )?;
        Ok(Json(json!({"selected":input.dictionary_id})))
    })
    .await
}

async fn invite(
    State(app): State<App>,
    User(id, value): User,
    Json(input): Json<Dictionary>,
) -> Output {
    if value["username"].as_str().unwrap_or("").is_empty() {
        return Err(Error::bad(
            "Для приглашений задайте Telegram username в профиле",
        ));
    }
    app.db(move |db| {
        if store::role(db,input.dictionary_id,id)?.as_deref() != Some("owner") {
            return Err(Error::forbidden("Приглашения может создавать только владелец"));
        }
        let code = random_code::<9>();
        let expires = Utc::now().timestamp() + 604800;
        db.execute("INSERT INTO dictionary_invites(code,dictionary_id,created_by,expires_at) VALUES (?,?,?,?)",
            params![code,input.dictionary_id,id,expires])?;
        Ok(Json(json!({"code":code,"expires_at":expires})))
    }).await
}

#[derive(Deserialize)]
struct Invite {
    code: String,
}

async fn redeem(State(app): State<App>, User(id, _): User, Json(input): Json<Invite>) -> Output {
    app.db(move |db| {
        use rusqlite::OptionalExtension;
        let dictionary: Option<i64> = db.query_row("UPDATE dictionary_invites SET redeemed_by=? WHERE code=?
            AND redeemed_by IS NULL AND expires_at>=unixepoch() RETURNING dictionary_id",
            params![id,input.code.trim()], |r| r.get(0)).optional()?;
        let dictionary = dictionary.ok_or_else(|| Error::bad("Код недействителен, просрочен или уже использован"))?;
        db.execute("INSERT OR IGNORE INTO dictionary_members(dictionary_id,telegram_id,role) VALUES (?,?,'member')", params![dictionary,id])?;
        Ok(Json(json!({"dictionary_id":dictionary})))
    }).await
}

async fn members(State(app): State<App>, User(id, _): User, Path(dictionary): Path<i64>) -> Output {
    app.db(move |db| {
        require_role(db,dictionary,id,false)?;
        Ok(Json(json!({"members":store::rows(db,"SELECT u.telegram_id,u.username,u.first_name,u.last_name,m.role
            FROM dictionary_members m JOIN users u ON u.telegram_id=m.telegram_id
            WHERE m.dictionary_id=? ORDER BY CASE m.role WHEN 'owner' THEN 0 ELSE 1 END,u.telegram_id",[dictionary])?})))
    }).await
}

#[derive(Deserialize)]
struct Member {
    dictionary_id: i64,
    telegram_id: i64,
}

async fn remove_member(
    State(app): State<App>,
    User(id, _): User,
    Json(input): Json<Member>,
) -> Output {
    app.db(move |db| {
        if store::role(db,input.dictionary_id,id)?.as_deref() != Some("owner") ||
            db.execute("DELETE FROM dictionary_members WHERE dictionary_id=? AND telegram_id=? AND role='member'",
                params![input.dictionary_id,input.telegram_id])? == 0 {
            return Err(Error::forbidden("Удалить участника может только владелец"));
        }
        Ok(Json(json!({"ok":true})))
    }).await
}

#[derive(Deserialize)]
struct Channel {
    channel_id: i64,
}
#[derive(Deserialize)]
struct Link {
    channel_id: i64,
    dictionary_id: i64,
}

async fn channel_info(api: &Telegram, id: i64, channel: i64, linking: bool) -> Result<Value> {
    if !api.admin(channel, id).await {
        return Err(Error::forbidden(if linking {
            "Подключить канал может только его администратор"
        } else {
            "Пользователь должен быть администратором этого канала"
        }));
    }
    let bot = api.call("getMe", json!({})).await?;
    if !api
        .admin(channel, bot["id"].as_i64().unwrap_or_default())
        .await
    {
        return Err(Error::bad("Сначала добавьте бота в канал администратором"));
    }
    Ok(api.call("getChat", json!({"chat_id":channel})).await?)
}

async fn check_channel(
    State(app): State<App>,
    User(id, _): User,
    Json(input): Json<Channel>,
) -> Output {
    Ok(Json(
        channel_info(&app.telegram()?, id, input.channel_id, false).await?,
    ))
}

async fn link_channel(
    State(app): State<App>,
    User(id, _): User,
    Json(Link {
        channel_id,
        dictionary_id,
    }): Json<Link>,
) -> Output {
    app.db(move |db| require_role(db, dictionary_id, id, true))
        .await?;
    let info = channel_info(&app.telegram()?, id, channel_id, true).await?;
    app.db(move |db| {
        require_role(db, dictionary_id, id, true)?;
        store::link_channel(
            db,
            channel_id,
            info["title"].as_str().unwrap_or(""),
            dictionary_id,
        )?;
        Ok(Json(
            json!({"channel_id":channel_id,"dictionary_id":dictionary_id,"enabled":true}),
        ))
    })
    .await
}

async fn unlink_channel(
    State(app): State<App>,
    User(id, _): User,
    Json(input): Json<Link>,
) -> Output {
    app.db(move |db| {
        require_role(db, input.dictionary_id, id, true)?;
        if db.execute(
            "UPDATE channel_links SET enabled=0 WHERE channel_id=? AND dictionary_id=?",
            params![input.channel_id, input.dictionary_id],
        )? == 0
        {
            return Err(Error(
                StatusCode::NOT_FOUND,
                "Канал не связан с этим словарём",
            ));
        }
        Ok(Json(json!({"ok":true})))
    })
    .await
}

async fn channels(State(app): State<App>, User(id, _): User) -> Output {
    app.db(move |db| Ok(Json(json!({"channels":store::rows(db,
        "SELECT c.channel_id,c.title,c.dictionary_id,d.name AS dictionary_name,c.enabled
        FROM channel_links c JOIN dictionaries d ON d.id=c.dictionary_id JOIN dictionary_members m ON m.dictionary_id=d.id
        WHERE m.telegram_id=? AND m.role='owner' ORDER BY c.channel_id",[id])?})))).await
}

async fn list_words(app: App, id: i64, page: Option<i64>) -> Output {
    app.db(move |db| {
        let dictionary = store::selected(db, id)?;
        require_role(db, dictionary, id, false)?;
        Ok(Json(json!({"words":store::words(db,dictionary,page)?})))
    })
    .await
}
async fn words(State(app): State<App>, User(id, _): User) -> Output {
    list_words(app, id, Some(1)).await
}
async fn review(State(app): State<App>, User(id, _): User) -> Output {
    list_words(app, id, None).await
}

#[derive(Deserialize)]
struct Word {
    hanzi: String,
    pinyin: String,
    translation: String,
}

async fn add_word(State(app): State<App>, User(id, _): User, Json(input): Json<Word>) -> Output {
    let word = [input.hanzi, input.pinyin, input.translation].map(|value| value.trim().to_owned());
    if word
        .iter()
        .zip([40, 80, 150])
        .any(|(value, limit)| value.is_empty() || value.chars().count() > limit)
    {
        return Err(Error::bad("Заполните все поля"));
    }
    app.db(move |db| {
        let dictionary = store::selected(db, id)?;
        require_role(db, dictionary, id, false)?;
        let created = store::add_words(db, dictionary, std::slice::from_ref(&word))? == 1;
        let [hanzi, pinyin, translation] = word;
        let row = store::rows(
            db,
            "SELECT id,hanzi,pinyin,translation FROM dictionary_words
            WHERE dictionary_id=? AND hanzi=? AND pinyin=? AND translation=?",
            params![dictionary, hanzi, pinyin, translation],
        )?;
        Ok(Json(json!({"word":row.first(),"created":created})))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Method, Request},
    };
    use tower::ServiceExt;

    async fn request(
        app: &Router,
        method: Method,
        path: &str,
        cookie: &str,
        data: Value,
    ) -> (StatusCode, HeaderMap, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(data.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
        (
            parts.status,
            parts.headers,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn init_data(id: i64, date: i64) -> String {
        let user = json!({"id":id,"username":format!("tester{id}"),"first_name":"Тест"});
        let check = format!("auth_date={date}\nuser={user}");
        let secret = mac(b"WebAppData", "1:test").finalize().into_bytes();
        let signature = hex::encode(mac(&secret, &check).finalize().into_bytes());
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("auth_date", &date.to_string())
            .append_pair("user", &user.to_string())
            .append_pair("hash", &signature)
            .finish()
    }

    async fn login(app: &Router, id: i64) -> String {
        let init = init_data(id, Utc::now().timestamp());
        let (status, heads, value) =
            request(app, Method::POST, "/api/auth", "", json!({"initData":init})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["user"]["id"], id);
        let cookie = heads[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("HttpOnly; Secure; SameSite=Lax"));
        cookie.split(';').next().unwrap().to_owned()
    }

    #[tokio::test]
    async fn mini_app_auth_invites_words_and_membership() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).unwrap();
        let app = router(
            store,
            "1:test".into(),
            "session-secret".into(),
            dir.path().to_owned(),
        );
        let now = Utc::now().timestamp();
        for init in [init_data(1, now - 86401), format!("{}0", init_data(1, now))] {
            assert_eq!(
                request(
                    &app,
                    Method::POST,
                    "/api/auth",
                    "",
                    json!({"initData":init})
                )
                .await
                .0,
                StatusCode::UNAUTHORIZED
            );
        }
        let owner = login(&app, 7001).await;
        let member = login(&app, 7002).await;
        let (status, _, dictionary) = request(
            &app,
            Method::POST,
            "/api/dictionaries",
            &owner,
            json!({"name":"Study group"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let id = &dictionary["dictionary_id"];
        let select = json!({"dictionary_id":id});
        let (status, _, invite) = request(
            &app,
            Method::POST,
            "/api/dictionaries/invite",
            &owner,
            select.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let code = json!({"code":invite["code"]});
        assert_eq!(
            request(
                &app,
                Method::POST,
                "/api/dictionaries/redeem",
                &member,
                code.clone()
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                &app,
                Method::POST,
                "/api/dictionaries/redeem",
                &member,
                code
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &app,
                Method::POST,
                "/api/dictionaries/select",
                &member,
                select.clone()
            )
            .await
            .0,
            StatusCode::OK
        );
        let word = json!({"hanzi":"你好","pinyin":"nǐ hǎo","translation":"привет"});
        assert_eq!(
            request(&app, Method::POST, "/api/words", &member, word.clone())
                .await
                .2["created"],
            true
        );
        assert_eq!(
            request(&app, Method::POST, "/api/words", &member, word.clone())
                .await
                .2["created"],
            false
        );
        assert_eq!(
            request(&app, Method::GET, "/api/words", &owner, Value::Null)
                .await
                .2["words"],
            json!([])
        );
        assert_eq!(
            request(
                &app,
                Method::POST,
                "/api/dictionaries/select",
                &owner,
                select
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, Method::GET, "/api/review", &owner, Value::Null)
                .await
                .2["words"][0]["hanzi"],
            word["hanzi"]
        );
        let members = format!("/api/dictionaries/{id}/members");
        assert_eq!(
            request(&app, Method::GET, &members, &member, Value::Null)
                .await
                .2["members"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let path = "/api/dictionaries/members";
        assert_eq!(
            request(
                &app,
                Method::DELETE,
                path,
                &member,
                json!({"dictionary_id":id,"telegram_id":7001})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                &app,
                Method::DELETE,
                path,
                &owner,
                json!({"dictionary_id":id,"telegram_id":7002})
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, Method::GET, "/api/words", &member, Value::Null)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_ne!(
            request(&app, Method::GET, "/api/me", &member, Value::Null)
                .await
                .2["dictionary_id"],
            *id
        );
    }

    #[tokio::test]
    async fn channel_link_checks_both_admins_and_dictionary_owner() {
        use crate::telegram::test_server;
        let remote = Router::new().route("/bot1:test/{method}",post(
            |Path(method): Path<String>, Json(payload): Json<Value>| async move {
                let result = match method.as_str() {
                    "getChatMember" => json!({"status":if payload["user_id"] == 7001 ||
                        (payload["user_id"] == 999 && payload["chat_id"] == -1001) {"administrator"} else {"member"}}),
                    "getMe" => json!({"id":999}),
                    "getChat" => json!({"title":"Study"}),
                    _ => panic!("Unexpected Telegram method {method}"),
                };
                Json(json!({"ok":true,"result":result}))
            }));
        let (telegram, server) = test_server(remote).await;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).unwrap();
        let app = with_app(
            App {
                store,
                bot_token: "1:test".into(),
                telegram,
                secret: "test".into(),
            },
            dir.path().to_owned(),
        );
        let owner = login(&app, 7001).await;
        let member = login(&app, 7002).await;
        let (_, _, dictionary) = request(
            &app,
            Method::POST,
            "/api/dictionaries",
            &owner,
            json!({"name":"Channels"}),
        )
        .await;
        let dictionary = &dictionary["dictionary_id"];
        let (_, _, member_dictionary) = request(
            &app,
            Method::POST,
            "/api/dictionaries",
            &member,
            json!({"name":"Member's dictionary"}),
        )
        .await;
        let path = "/api/channels/link";
        let link = json!({"channel_id":-1001,"dictionary_id":dictionary});
        assert_eq!(
            request(&app, Method::POST, path, &member, link.clone())
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                &app,
                Method::POST,
                path,
                &member,
                json!({"channel_id":-1001,"dictionary_id":member_dictionary["dictionary_id"]})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                &app,
                Method::POST,
                path,
                &owner,
                json!({"channel_id":-1002,"dictionary_id":dictionary})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(&app, Method::POST, path, &owner, link.clone())
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, Method::GET, "/api/channels", &owner, Value::Null)
                .await
                .2["channels"][0]["enabled"],
            1
        );
        assert_eq!(
            request(&app, Method::POST, "/api/channels/unlink", &owner, link)
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, Method::GET, "/api/channels", &owner, Value::Null)
                .await
                .2["channels"][0]["enabled"],
            0
        );
        server.abort();
    }
}
