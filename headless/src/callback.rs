use anyhow::{Context, Result, anyhow, ensure};
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::Serialize;
use std::{
    collections::HashSet,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Serialize)]
pub struct Incoming {
    pub message_id: String,
    pub group_id: String,
    pub chat_id: String,
    pub chat_type: &'static str,
    pub room_name: String,
    pub sender_id: String,
    pub created_ms: i64,
    pub kind: &'static str,
    pub text: Option<String>,
}

pub struct Callback {
    url: Url,
    client: Client,
    cursor: Cursor,
    started_ms: i64,
    live_ids: HashSet<String>,
    live_order: std::collections::VecDeque<String>,
}

struct Cursor {
    newest_ms: i64,
    delivered: HashSet<String>,
}

impl Cursor {
    fn since(start_ms: i64) -> Self {
        Self {
            newest_ms: start_ms,
            delivered: HashSet::new(),
        }
    }

    fn send_new(
        &mut self,
        mut rows: Vec<Incoming>,
        mut post: impl FnMut(&Incoming) -> Result<()>,
    ) -> Result<()> {
        rows.sort_by_key(|row| row.created_ms);
        for row in rows {
            if row.created_ms < self.newest_ms || self.delivered.contains(&row.message_id) {
                continue;
            }
            post(&row)?;
            if row.created_ms > self.newest_ms {
                self.newest_ms = row.created_ms;
                self.delivered.clear();
            }
            self.delivered.insert(row.message_id);
        }
        Ok(())
    }
}

impl Callback {
    pub fn new(value: &str) -> Result<Self> {
        let url = Url::parse(value).map_err(|_| anyhow!("CALLBACK_URL 格式不符"))?;
        ensure!(
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none(),
            "CALLBACK_URL 需為 HTTPS 網址，不可包含帳密或片段"
        );
        let client = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .context("無法建立 callback HTTP client")?;
        let start_ms = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        Ok(Self {
            url,
            client,
            cursor: Cursor::since(start_ms.saturating_add(1)),
            started_ms: start_ms.saturating_add(1),
            live_ids: HashSet::new(),
            live_order: std::collections::VecDeque::new(),
        })
    }

    pub fn listen_since_ms(&self) -> i64 {
        self.started_ms
    }

    pub fn since_ms(&self) -> i64 {
        self.cursor.newest_ms
    }

    pub fn send(&mut self, row: &Incoming) -> Result<()> {
        let key = format!("{}:{}", row.chat_id, row.message_id);
        if row.created_ms < self.started_ms || self.live_ids.contains(&key) {
            return Ok(());
        }
        Self::post(&self.client, &self.url, row)?;
        self.live_ids.insert(key.clone());
        self.live_order.push_back(key);
        if self.live_order.len() > 4096
            && let Some(old) = self.live_order.pop_front()
        {
            self.live_ids.remove(&old);
        }
        Ok(())
    }

    pub fn send_new(&mut self, rows: Vec<Incoming>) -> Result<()> {
        let (client, url) = (&self.client, &self.url);
        self.cursor
            .send_new(rows, |row| Self::post(client, url, row))
    }

    fn post(client: &Client, url: &Url, row: &Incoming) -> Result<()> {
        let response = client
            .post(url.clone())
            .header("Idempotency-Key", &row.message_id)
            .json(row)
            .send()
            .map_err(|_| anyhow!("callback 連線失敗或逾時"))?;
        ensure!(
            response.status().is_success(),
            "callback HTTP {}",
            response.status()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, ms: i64, kind: &'static str) -> Incoming {
        Incoming {
            message_id: id.into(),
            group_id: "c-test".into(),
            chat_id: "c-test".into(),
            chat_type: "group",
            room_name: "測試群".into(),
            sender_id: "u-test".into(),
            created_ms: ms,
            kind,
            text: (kind == "text").then(|| "測試訊息".to_owned()),
        }
    }

    #[test]
    fn skips_old_and_duplicates_but_keeps_same_timestamp_and_retries() {
        let mut cursor = Cursor::since(101);
        let mut delivered = Vec::new();
        assert!(
            cursor
                .send_new(
                    vec![
                        row("old", 100, "text"),
                        row("a", 101, "text"),
                        row("b", 101, "image")
                    ],
                    |v| {
                        if v.message_id == "b" {
                            anyhow::bail!("temporary");
                        }
                        delivered.push(v.message_id.clone());
                        Ok(())
                    }
                )
                .is_err()
        );
        cursor
            .send_new(
                vec![
                    row("a", 101, "text"),
                    row("b", 101, "image"),
                    row("b", 101, "image"),
                    row("c", 102, "audio"),
                ],
                |v| {
                    delivered.push(v.message_id.clone());
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(delivered, ["a", "b", "c"]);
    }

    #[test]
    fn attachment_is_metadata_only() {
        let json = serde_json::to_value(row("abc", 101, "video")).unwrap();
        assert_eq!(json["kind"], "video");
        assert_eq!(json["room_name"], "測試群");
        assert_eq!(json["sender_id"], "u-test");
        assert_eq!(json["created_ms"], 101);
        assert!(json["text"].is_null());
        assert!(json.get("download_url").is_none());
    }

    #[test]
    fn rejects_cleartext_and_embedded_credentials() {
        assert!(Callback::new("http://example.invalid/").is_err());
        assert!(Callback::new("https://user:pass@example.invalid/").is_err());
    }
}
