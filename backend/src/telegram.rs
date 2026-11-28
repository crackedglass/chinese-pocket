use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct Telegram {
    token: String,
    client: reqwest::Client,
    base: String,
}

#[derive(Debug)]
pub struct Error {
    pub code: i64,
    pub retry_after: u64,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ошибка Telegram ({})", self.code)
    }
}
impl std::error::Error for Error {}

impl Error {
    fn invalid() -> Self {
        Self {
            code: 0,
            retry_after: 0,
        }
    }
}

impl Telegram {
    pub fn new(token: String) -> Self {
        Self {
            token,
            client: reqwest::Client::new(),
            base: "https://api.telegram.org".into(),
        }
    }

    #[cfg(test)]
    pub fn for_test(token: String, base: String) -> Self {
        Self {
            base,
            ..Self::new(token)
        }
    }

    pub async fn call(&self, method: &str, payload: Value) -> Result<Value, Error> {
        let mut response = self
            .client
            .post(format!("{}/bot{}/{method}", self.base, self.token))
            .timeout(Duration::from_secs(20))
            .json(&payload)
            .send()
            .await
            .map_err(|_| Error::invalid())?;
        let code = response.status().as_u16().into();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(0);
        let body = read_limited(&mut response, 16 * 1024 * 1024).await;
        let data: Value = body
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        if data["ok"] == true && data.get("result").is_some() {
            return Ok(data["result"].clone());
        }
        Err(Error {
            code: data["error_code"]
                .as_i64()
                .unwrap_or(if code == 200 { 0 } else { code }),
            retry_after: data["parameters"]["retry_after"]
                .as_u64()
                .unwrap_or(retry_after),
        })
    }

    pub async fn admin(&self, channel: i64, user: i64) -> bool {
        self.call("getChatMember", json!({"chat_id":channel,"user_id":user}))
            .await
            .is_ok_and(|member| {
                matches!(member["status"].as_str(), Some("administrator" | "creator"))
            })
    }

    pub async fn download(&self, id: &str, limit: usize) -> Result<Vec<u8>, Error> {
        let file = self.call("getFile", json!({"file_id":id})).await?;
        if file["file_size"].as_u64().unwrap_or(0) > limit as u64 {
            return Err(Error::invalid());
        }
        let path = file["file_path"]
            .as_str()
            .filter(|path| !path.is_empty())
            .ok_or_else(Error::invalid)?;
        let mut url = url::Url::parse(&format!("{}/file/bot{}/", self.base, self.token))
            .map_err(|_| Error::invalid())?;
        url.path_segments_mut()
            .map_err(|_| Error::invalid())?
            .pop_if_empty()
            .extend(path.split('/'));
        let mut response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| Error::invalid())?;
        let bytes = read_limited(&mut response, limit).await?;
        if bytes.is_empty() {
            return Err(Error::invalid());
        }
        Ok(bytes)
    }
}

async fn read_limited(response: &mut reqwest::Response, limit: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::invalid())? {
        if bytes.len() + chunk.len() > limit {
            return Err(Error::invalid());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
pub async fn test_server(router: axum::Router) -> (Telegram, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (Telegram::for_test("1:test".to_owned(), base), server)
}
