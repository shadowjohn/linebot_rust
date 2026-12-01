use crate::qr::QrFile;
use crate::{
    callback::{Callback, Incoming},
    delivery::Part,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use line_rs::{
    Device,
    client::{
        Chat, Client, ClientEvent, InitOptions, ListenOptions, login_with_auth_token,
        login_with_qr, message::TalkMessage,
    },
    storage::{FileStorage, Storage},
};
use serde::Serialize;
use std::{
    collections::HashMap,
    io::{self, IsTerminal},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{runtime::Runtime, sync::broadcast::error::RecvError};

const TOKEN_KEY: &str = "3wa:headless:authorized_access";
const QUIET: Duration = Duration::from_secs(30);

pub struct Session {
    rt: Runtime,
    client: Client,
    chat: Chat,
}

#[derive(Serialize)]
pub struct PreviewRow {
    created_ms: Option<i64>,
    text: String,
}

pub struct Dispatcher {
    rt: Runtime,
    client: Client,
}

impl Dispatcher {
    pub fn open(path: &Path) -> Result<Self> {
        let rt = Runtime::new()?;
        let client = rt.block_on(authorized_client(path))?;
        rt.block_on(persist_access(&client))?;
        Ok(Self { rt, client })
    }

    pub fn rooms(&self) -> Result<Vec<Chat>> {
        self.rt.block_on(async {
            let chats = tokio::time::timeout(QUIET, self.client.fetch_joined_chats())
                .await
                .map_err(|_| anyhow!("查詢已加入的群組逾時"))?
                .map_err(|_| anyhow!("無法查詢已加入的群組"))?;
            Ok(chats
                .into_iter()
                .filter(|chat| chat.mid().starts_with('c') || chat.mid().starts_with('r'))
                .collect())
        })
    }

pub fn compat_probe_11(&self, attempt_path: &Path) -> Result<()> {
        let rooms = self.rooms()?;
        let mut matches = rooms.iter().filter(|chat| chat.name() == "18歲屁孩禁區");
        let chat = matches.next().context("找不到 #11 指定群")?;
        ensure!(matches.next().is_none(), "找到了同名群，不送測試訊息");
        self.rt.block_on(async {
            let state = self.client.base.e2ee_chat_state(chat.mid()).await;
            ensure!(
                compat_probe_allowed(chat.mid(), &state),
                "目前沒有已知的一般模式群組狀態，不送測試訊息"
            );
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(attempt_path)
                .context("已有測試紀錄或無法建立紀錄；不發送")?
                .sync_all()?;
            let input = line_rs::client::message::MessageInput::from(
                "【狐寶寶】SystemReport 舊群發訊測試，請忽略。",
            ).e2ee(false);
            tokio::time::timeout(QUIET, self.client.send_message(chat.mid(), input))
                .await
                .map_err(|_| anyhow!("一次性測試逾時，結果待核對，未重送"))?
                .map_err(|err| anyhow!("一次性測試未確認：{}；不重送", send_error_label(&err)))?;
            if persist_access(&self.client).await.is_err() {
                eprintln!("LINE 已接受，但本機授權狀態保存失敗");
            }
            println!("LINE 已接受 #11 測試文字，尚未核對聊天室實際收件。");
            Ok(())
        })
    }

    pub fn send(&self, chat: &Chat, part: Part, fallback_room: Option<&str>) -> Result<()> {
        send_part(&self.rt, &self.client, chat, part, fallback_room)
    }
}

impl Session {
    pub fn qr(path: &Path) -> Result<()> {
        ensure!(
            io::stderr().is_terminal(),
            "QR 授權只能在本人可操作的終端機執行"
        );
        let store = storage(path)?;
        let rt = Runtime::new()?;
        rt.block_on(async {
            ensure!(
                store
                    .get_string(TOKEN_KEY)
                    .await
                    .map_err(|_| anyhow!("無法讀取私有 session"))?
                    .is_none(),
                "已有本機 session；先用 check，若授權已撤銷請另建私人目錄重新授權"
            );
            let image = Arc::new(QrFile::new(path.parent().context("找不到私人目錄")?));
            let qr_image = Arc::clone(&image);
            let client = tokio::time::timeout(
                Duration::from_secs(180),
                login_with_qr(
                    init(store),
                    move |url| {
                        if qr_image.write_png(url.as_bytes()).is_ok() {
                            eprintln!("請開啟這張本機圖片，用自己的手機 LINE 掃描：");
                            eprintln!("{}", qr_image.path().display());
                            eprintln!("請勿共用圖片。");
                        } else {
                            eprintln!("無法產生 QR 圖檔，請停止重試。");
                        }
                    },
                    |pin| {
                        if pin.chars().all(|c| c.is_ascii_digit()) {
                            eprintln!("請在手機 LINE 輸入：{pin}");
                        }
                    },
                ),
            )
            .await
            .map_err(|_| anyhow!("QR 授權逾時"))?
            .map_err(|_| anyhow!("LINE QR 授權失敗；未送出訊息"))?;
            persist_access(&client).await?;
            println!("授權完成，未讀取聊天或發送訊息。");
            Ok(())
        })
    }

    pub fn open(path: &Path, id: &str, name: &str) -> Result<Self> {
        ensure!(
            id.len() == 33
                && id.starts_with('c')
                && id[1..].bytes().all(|c| c.is_ascii_hexdigit())
                && !name.is_empty(),
            "請指定一般 LINE 群組的 ID 與確切名稱（不支援 OpenChat）"
        );
        let rt = Runtime::new()?;
        let (client, chat) = rt.block_on(async {
            let client = authorized_client(path).await?;
            let chat = tokio::time::timeout(QUIET, client.get_chat(id))
                .await
                .map_err(|_| anyhow!("查詢指定群組逾時"))?
                .map_err(|_| anyhow!("找不到指定群組或帳號無權存取"))?;
            ensure!(
                chat.mid() == id && chat.name() == name,
                "群組 ID 或名稱未能吻合"
            );
            persist_access(&client).await?;
            Ok::<_, anyhow::Error>((client, chat))
        })?;
        Ok(Self { rt, client, chat })
    }

    pub fn listen_all(path: &Path, callback: &mut Callback) -> Result<()> {
        let dir = path.parent().context("找不到私人目錄")?;
        let stop = dir.join("stop");
        if stop.is_file() {
            return Ok(());
        }
        let rt = Runtime::new()?;
        let client = rt.block_on(authorized_client(path))?;
        let own_id = client
            .mid()
            .filter(|id| !id.is_empty())
            .context("無法確認帳號身分")?;
        let mut events = client.subscribe();
        let handle = {
            let _entered = rt.enter();
            client.listen(ListenOptions {
                talk: true,
                square: false,
                polling: true,
            })
        };
        let mut titles = HashMap::<String, String>::new();
        println!("已監聽這個帳號的新私訊與一般群組（含聊天室，不含 OpenChat）。");
        let result = (|| {
            while !stop.is_file() {
                ensure!(!handle.is_finished(), "LINE 監聽已結束，請重新啟動");
                let message = match rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(1), events.recv()).await
                }) {
                    Ok(Ok(ClientEvent::Message(msg))) => msg,
                    Ok(Err(RecvError::Lagged(n))) => {
                        eprintln!("LINE 監聽落後，略過 {n} 個事件（含非訊息事件）");
                        continue;
                    }
                    Ok(Err(RecvError::Closed)) => bail!("LINE 監聽通道已關閉"),
                    _ => continue,
                };
                if stop.is_file() {
                    break;
                }
                let Some(created_ms) = message.raw["createdTime"].as_i64() else {
                    continue;
                };
                if created_ms < callback.listen_since_ms() {
                    continue;
                }
                let chat_id = message.chat_mid();
                let chat_type = if chat_id.starts_with('u') {
                    "direct"
                } else if chat_id.starts_with('c') {
                    "group"
                } else if chat_id.starts_with('r') {
                    "room"
                } else {
                    continue;
                };
                let Some(mut row) =
                    incoming_row(&message, &own_id, &chat_id, chat_type, created_ms)
                else {
                    continue;
                };
                if let Some(title) = titles.get(&chat_id) {
                    row.room_name.clone_from(title);
                } else if let Ok(Some(title)) = rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(3), async {
                        if chat_type == "direct" {
                            client
                                .get_user(&chat_id)
                                .await
                                .ok()?
                                .display_name()
                                .map(str::to_owned)
                        } else {
                            let chat = client.get_chat(&chat_id).await.ok()?;
                            (!chat.name().is_empty()).then(|| chat.name().to_owned())
                        }
                    })
                    .await
                }) {
                    if titles.len() >= 512 {
                        titles.clear();
                    }
                    titles.insert(chat_id, title.clone());
                    row.room_name = title;
                }
                if stop.is_file() {
                    break;
                }
                if let Err(err) = callback.send(&row) {
                    eprintln!("callback：{err}（接收端未確認）");
                }
            }
            Ok(())
        })();
        handle.abort();
        let _ = rt.block_on(persist_access(&client));
        result
    }

    pub fn send(&self, part: Part) -> Result<()> {
        send_part(&self.rt, &self.client, &self.chat, part, None)
    }

    pub fn read(&self, n: i32) -> Result<Vec<PreviewRow>> {
        self.read_rows(n, None, |msg| {
            (msg.content_type() == "NONE" && !msg.text().is_empty()).then(|| PreviewRow {
                created_ms: msg.raw["createdTime"].as_i64(),
                text: msg.text().to_owned(),
            })
        })
    }

    pub fn incoming(&self, n: i32, since_ms: i64, room_name: &str) -> Result<Vec<Incoming>> {
        let own_id = self
            .client
            .mid()
            .filter(|id| !id.is_empty())
            .context("無法確認帳號身分")?;
        self.read_rows(n, Some(since_ms), |msg| {
            let mut row = incoming_row(
                &msg,
                &own_id,
                self.chat.mid(),
                "group",
                msg.raw["createdTime"].as_i64()?,
            )?;
            row.room_name = room_name.to_owned();
            Some(row)
        })
    }

    fn read_rows<T>(
        &self,
        n: i32,
        since_ms: Option<i64>,
        map: impl Fn(TalkMessage) -> Option<T>,
    ) -> Result<Vec<T>> {
        self.rt.block_on(async {
            let rows = tokio::time::timeout(QUIET, async {
                let values = self
                    .client
                    .base
                    .talk()
                    .get_recent_messages_v2(self.chat.mid(), n)
                    .await
                    .map_err(|_| anyhow!("無法取回指定群的近況"))?;
                let values = values.as_list().context("LINE 回傳格式不符")?;
                let mut result = Vec::new();
                for row in values.iter().take(n as usize) {
                    if row["to"].as_str() != Some(self.chat.mid())
                        || since_ms.is_some_and(|since| {
                            row["createdTime"].as_i64().is_none_or(|ms| ms < since)
                        })
                    {
                        continue;
                    }
                    let Ok(msg) = TalkMessage::from_raw(self.client.clone(), row.clone()).await
                    else {
                        continue;
                    };
                    result.extend(map(msg));
                }
                Ok::<_, anyhow::Error>(result)
            })
            .await
            .map_err(|_| anyhow!("讀取指定群逾時"))??;
            persist_access(&self.client).await?;
            Ok(rows)
        })
    }
}

fn send_part(rt: &Runtime, client: &Client, chat: &Chat, part: Part, fallback_room: Option<&str>) -> Result<()> {
    rt.block_on(async {
        let is_text = matches!(&part, Part::Text(_));
        let result = tokio::time::timeout(QUIET, async {
            match part {
                Part::Text(text) => {
                    match chat.send_message(text.as_str()).await {
                        Ok(_) => {}
                        Err(err) if fallback_room.is_some() && is_e2ee_unsupported(&err) => {
                            let state = client.base.e2ee_chat_state(chat.mid()).await;
                            if !text_fallback_allowed(fallback_room, chat.name(), chat.mid(), &err, &state) {
                                return Err(err);
                            }
                            eprintln!("通報群無可用的端對端加密狀態；改用一般模式嘗試一次文字發送。");
                            let input = line_rs::client::message::MessageInput::from(text).e2ee(false);
                            client.send_message(chat.mid(), input).await?;
                        }
                        Err(err) => return Err(err),
                    }
                }
                Part::Image(bytes, filename) => {
                    chat.send_image(bytes, Some(&filename)).await?;
                }
            }
            Ok::<_, line_rs::Error>(())
        })
        .await
        .map_err(|_| anyhow!("LINE 發送逾時"))?;
        if let Err(err) = result {
            let label = send_error_label(&err);
            if is_text && is_e2ee_unsupported(&err) {
                let state = tokio::time::timeout(
                    Duration::from_secs(1),
                    client.base.e2ee_chat_state(chat.mid()),
                )
                .await;
                if let Ok(state) = state {
                    if let Some(detail) = text_e2ee_diagnostic(&err, chat.mid(), &state) {
                        bail!("{label}；加密狀態：{detail}");
                    }
                }
            }
            bail!("{label}");
        }
        persist_access(client)
            .await
            .context("LINE 已接收這段，但本機授權狀態保存失敗")
    })
}

fn text_fallback_allowed(
    fallback_room: Option<&str>,
    chat_name: &str,
    chat_mid: &str,
    err: &line_rs::Error,
    state: &line_rs::e2ee::E2eeChatState,
) -> bool {
    (fallback_room == Some("*") || fallback_room == Some(chat_name))
        && is_e2ee_unsupported(err)
        && compat_probe_allowed(chat_mid, state)
}

fn compat_probe_allowed(mid: &str, state: &line_rs::e2ee::E2eeChatState) -> bool {
    mid.starts_with('c') && *state == line_rs::e2ee::E2eeChatState::plain()
}

fn is_e2ee_unsupported(err: &line_rs::Error) -> bool {
    matches!(err, line_rs::Error::Internal { kind, .. } if kind == "Not support E2EE")
}

fn text_e2ee_diagnostic(
    err: &line_rs::Error,
    mid: &str,
    state: &line_rs::e2ee::E2eeChatState,
) -> Option<String> {
    if !is_e2ee_unsupported(err) {
        return None;
    }
    let chat_type = match mid.as_bytes().first() {
        Some(b'c') => "group",
        Some(b'r') => "room",
        _ => "other",
    };
    Some(format!(
        "chat={chat_type} known={} usable={} key_present={} text_allowed={}",
        state.known,
        state.usable,
        state.key_id.is_some(),
        state.allows(0)
    ))
}

fn send_error_label(err: &line_rs::Error) -> String {
    if let Some(code) = err.error_code() {
        return match code {
            line_rs::error::ErrorCode::Unknown(raw) => raw
                .parse::<i32>()
                .map(|code| format!("LINE 回傳錯誤碼 {code}"))
                .unwrap_or_else(|_| "LINE 回傳未知錯誤碼".to_owned()),
            code => format!("LINE 回傳 {code:?}"),
        };
    }
    if let Some(status) = err.http_status() {
        return format!("LINE HTTP {status}");
    }
    if err.is_timeout() {
        return "LINE 網路逾時".into();
    }
    if err.is_network() {
        return "LINE 網路傳輸失敗".into();
    }
    match err {
        line_rs::Error::Crypto(_) => "LINE 加密處理失敗",
        line_rs::Error::Io(_) => "LINE 本機讀寫失敗",
        line_rs::Error::Thrift(_) | line_rs::Error::Json(_) => "LINE 回傳格式解析失敗",
        line_rs::Error::Internal { kind, .. } => match kind.as_str() {
            "NotAuthorized" | "LoggedOut" => "LINE 授權失效",
            "ClientClosed" => "LINE 客戶端已關閉（ClientClosed）",
            "NoE2EEKey" => "LINE 缺少端對端加密金鑰（NoE2EEKey）",
            "E2EEKeyMissing" => "LINE 找不到指定的加密金鑰（E2EEKeyMissing）",
            "E2EEKeyMismatch" => "LINE 端對端加密金鑰不符（E2EEKeyMismatch）",
            "Not support E2EE" => "LINE 聊天不支援端對端加密（E2eeUnsupported）",
            "TypeError" => "LINE 客戶端資料格式不符（TypeError）",
            "GrpcError" => "LINE 客戶端通訊錯誤（GrpcError）",
            "ObsError" => "LINE 附件上傳失敗",
            _ => "LINE 客戶端內部錯誤",
        },
        _ => "LINE 未確認這段發送",
    }
    .to_owned()
}

#[test]
fn send_error_does_not_leak_raw_payload() {
    let err = line_rs::Error::Internal {
        kind: "ObsError".into(),
        message: "synthetic private token".into(),
    };
    let label = send_error_label(&err);
    assert!(label.contains("附件"));
    assert!(!label.contains("synthetic"));
}

fn incoming_row(
    msg: &TalkMessage,
    own_id: &str,
    chat_id: &str,
    chat_type: &'static str,
    created_ms: i64,
) -> Option<Incoming> {
    let sender_id = msg.from().id;
    if sender_id.is_empty() || sender_id == own_id || msg.id().is_empty() {
        return None;
    }
    let kind = match msg.content_type().as_str() {
        "NONE" if !msg.text().is_empty() => "text",
        "IMAGE" => "image",
        "AUDIO" => "audio",
        "VIDEO" => "video",
        "FILE" => "file",
        _ => return None,
    };
    Some(Incoming {
        message_id: msg.id().to_owned(),
        group_id: if chat_type == "group" {
            chat_id.to_owned()
        } else {
            String::new()
        },
        chat_id: chat_id.to_owned(),
        chat_type,
        room_name: chat_id.to_owned(),
        sender_id,
        created_ms,
        kind,
        text: (kind == "text").then(|| msg.text().to_owned()),
    })
}

async fn authorized_client(path: &Path) -> Result<Client> {
    ensure!(path.is_file(), "未有獨立 LINE 授權，請先本人以 login 掃 QR");
    let store = storage(path)?;
    let token = store
        .get_string(TOKEN_KEY)
        .await
        .map_err(|_| anyhow!("無法讀取私有 session"))?
        .filter(|t| !t.is_empty())
        .context("找不到本程式專用授權 session")?;
    tokio::time::timeout(QUIET, login_with_auth_token(&token, init(store)))
        .await
        .map_err(|_| anyhow!("LINE 連線逾時"))?
        .map_err(|_| anyhow!("LINE 無法恢復獨立 session；若已撤銷需本人重掃 QR"))
}

fn storage(path: &Path) -> Result<Arc<dyn Storage>> {
    Ok(Arc::new(
        FileStorage::new(path).map_err(|_| anyhow!("無法開啟私有 session"))?,
    ))
}

fn init(store: Arc<dyn Storage>) -> InitOptions {
    InitOptions::new(Device::DesktopWin)
        .device_name("3WA headless test")
        .storage_arc(store)
}

async fn persist_access(client: &Client) -> Result<()> {
    let token = client
        .auth_token()
        .filter(|s| !s.is_empty())
        .context("LINE 授權已失效")?;
    let storage = &client.base.storage;
    let previous = storage
        .get_string(TOKEN_KEY)
        .await
        .map_err(|_| anyhow!("無法讀取私有 session"))?;
    if previous.as_deref() != Some(token.as_str()) {
        storage
            .set(TOKEN_KEY, token.into())
            .await
            .map_err(|_| anyhow!("無法保存私有 session"))?;
    }
    Ok(())
}

#[test]
fn send_diagnostic_distinguishes_internal_failures_without_logging_details() {
    for (kind, expected) in [
        ("NoE2EEKey", "NoE2EEKey"),
        ("E2EEKeyMissing", "E2EEKeyMissing"),
        ("E2EEKeyMismatch", "E2EEKeyMismatch"),
        ("Not support E2EE", "E2eeUnsupported"),
        ("ClientClosed", "ClientClosed"),
        ("TypeError", "TypeError"),
        ("GrpcError", "GrpcError"),
    ] {
        let err = line_rs::Error::internal(kind, "PRIVATE_DIAGNOSTIC_PAYLOAD");
        let label = send_error_label(&err);
        assert!(label.contains(expected), "{kind}: {label}");
        assert!(!label.contains("PRIVATE_DIAGNOSTIC_PAYLOAD"));
    }
    let err = line_rs::Error::internal("PRIVATE_KIND", "PRIVATE_PAYLOAD");
    assert!(!send_error_label(&err).contains("PRIVATE"));
}

#[test]
fn unsupported_text_diagnostic_reports_only_group_state_flags() {
    let mut state = line_rs::e2ee::E2eeChatState::plain();
    state.key_id = Some(987654321);
    let err = line_rs::Error::internal("Not support E2EE", "private room and token");
    let detail = text_e2ee_diagnostic(&err, "cPRIVATE_CHAT", &state);
    assert_eq!(detail.as_deref(), Some("chat=group known=true usable=false key_present=true text_allowed=false"));
    let unknown = line_rs::e2ee::E2eeChatState::default();
    assert_eq!(text_e2ee_diagnostic(&err, "rPRIVATE_ROOM", &unknown).as_deref(),
               Some("chat=room known=false usable=false key_present=false text_allowed=false"));
    assert!(text_e2ee_diagnostic(&line_rs::Error::internal("Other", "private"), "cPRIVATE_CHAT", &state).is_none());
}

#[test]
fn compatibility_probe_only_accepts_explicit_plain_group_state() {
    let plain = line_rs::e2ee::E2eeChatState::plain();
    assert!(compat_probe_allowed("c", &plain));
    assert!(!compat_probe_allowed("r", &plain));
    assert!(!compat_probe_allowed("c", &Default::default()));
    let mut keyed = plain.clone();
    keyed.usable = true;
    keyed.key_id = Some(123);
    assert!(!compat_probe_allowed("c", &keyed));
}

#[test]
fn text_fallback_requires_selected_room_and_exact_explicit_non_e2ee_state() {
    let rejected = line_rs::Error::internal("Not support E2EE", "private");
    let timeout = line_rs::Error::internal("TimeoutError", "private");
    let plain = line_rs::e2ee::E2eeChatState::plain();
    let unknown = line_rs::e2ee::E2eeChatState::default();
    let allowed = Some("approved");
    assert!(text_fallback_allowed(allowed, "approved", "c1", &rejected, &plain));
    assert!(text_fallback_allowed(Some("*"), "other", "c2", &rejected, &plain));
    assert!(!text_fallback_allowed(Some("*"), "other", "r2", &rejected, &plain));
    assert!(!text_fallback_allowed(None, "approved", "c1", &rejected, &plain));
    assert!(!text_fallback_allowed(allowed, "different", "c1", &rejected, &plain));
    assert!(!text_fallback_allowed(allowed, "approved", "r1", &rejected, &plain));
    assert!(!text_fallback_allowed(allowed, "approved", "c1", &timeout, &plain));
    assert!(!text_fallback_allowed(allowed, "approved", "c1", &rejected, &unknown));
}
