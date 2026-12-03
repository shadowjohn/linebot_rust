mod callback;
mod delivery;
mod diagnostics;
mod line;
mod qr;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use delivery::{Journal, Outcome, Part, plan};
use diagnostics::Diagnostics;
use line::Session;
use linebot_rust::{config::Settings, work_api::WorkApi};
use std::{env, fs, path::PathBuf, thread, time::Duration};

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["--help"] | ["-h"] => {
            println!(
                "linebot_headless login [private-dir]\nlinebot_headless listen [private-dir]\nlinebot_headless once|run\nlinebot_headless check [private-dir] <group-id> <room-name>\nlinebot_headless read [private-dir] <group-id> <room-name> <1-20>\nlinebot_headless once|run <group-id> <room-name>\nlinebot_headless once|run <private-dir> <group-id> <room-name> <test-queue.ini>\nDefault: session.json and config.ini next to the executable."
            );
            Ok(())
        }
        ["login", dirs @ ..] if dirs.len() <= 1 => {
            let dir = state_dir(dirs.first().copied())?;
            let _journal = Journal::open(&dir.join("jobs.jsonl"))?;
            Session::qr(&dir.join("session.json"))
        }
        ["test-18room-once", dir] => {
            let dir = state_dir(Some(dir))?;
            let _journal = Journal::open(&dir.join("jobs.jsonl"))?;
            let attempt = dir.join("compat-test-11.attempted");
            ensure!(!attempt.exists(), "已嘗試 #11，請先核對聊天室，不重送");
            let dispatcher = line::Dispatcher::open(&dir.join("session.json"))?;
            dispatcher.compat_probe_11(&attempt)
        }
        ["listen", dirs @ ..] if dirs.len() <= 1 => {
            let dir = state_dir(dirs.first().copied())?;
            let config = fs::read_to_string(dir.join("config.ini"))
                .context("無法讀取私人目錄的 config.ini")?;
            let Some(url) = Settings::callback_url_from_ini(&config) else {
                println!("CALLBACK_URL 未設定；只處理 API 發訊，不轉送收訊。");
                return dispatch_all(&dir, &config, false);
            };
            let mut callback = callback::Callback::new(&url)?;
            let _journal = Journal::open(&dir.join("jobs.jsonl"))?;
            Session::listen_all(&dir.join("session.json"), &mut callback)
        }
        ["check", dirs @ .., id, name] if dirs.len() <= 1 => {
            let dir = state_dir(dirs.first().copied())?;
            let _journal = Journal::open(&dir.join("jobs.jsonl"))?;
            Session::open(&dir.join("session.json"), id, name)?;
            println!("LINE 授權與指定群組已核對；未讀聊天、未發送。");
            Ok(())
        }
        ["read", dirs @ .., id, name, count] if dirs.len() <= 1 => {
            let n: i32 = count
                .parse()
                .ok()
                .filter(|n| (1..=20).contains(n))
                .context("筆數須為 1–20")?;
            let dir = state_dir(dirs.first().copied())?;
            let _journal = Journal::open(&dir.join("jobs.jsonl"))?;
            let session = Session::open(&dir.join("session.json"), id, name)?;
            let rows = session.read(n)?;
            println!("{}", serde_json::to_string(&rows)?);
            Ok(())
        }
        [mode @ ("once" | "run")] => {
            let dir = state_dir(None)?;
            let config = fs::read_to_string(dir.join("config.ini"))
                .context("無法讀取私人目錄的 config.ini")?;
            dispatch_all(&dir, &config, *mode == "once")
        }
        [mode @ ("once" | "run"), rest @ ..] => {
            let (dir, id, name, ini) = match rest {
                [id, name] => {
                    let dir = state_dir(None)?;
                    let ini = dir.join("config.ini");
                    (dir, *id, *name, ini)
                }
                [dir, id, name, ini] => (state_dir(Some(dir))?, *id, *name, PathBuf::from(ini)),
                _ => bail!("參數不符，請執行 --help"),
            };
            let config = fs::read_to_string(&ini)
                .with_context(|| format!("無法讀取指定測試佇列設定：{}", ini.display()))?;
            let settings = Settings::parse_ini(&config)?;
            ensure!(
                settings.service_url.starts_with("https://"),
                "派工服務須使用 HTTPS"
            );
            let api = WorkApi::new(&settings).map_err(|_| anyhow::anyhow!("無法建立派工連線"))?;
            let mut journal = Journal::open(&dir.join("jobs.jsonl"))?;
            let mut callback = if *mode == "run" {
                settings
                    .callback_url
                    .as_deref()
                    .map(callback::Callback::new)
                    .transpose()?
            } else {
                None
            };
            let session = Session::open(&dir.join("session.json"), id, name)?;
            loop {
                if dir.join("stop").is_file() {
                    break;
                }
                if let Some(callback) = &mut callback {
                    if let Err(err) = session
                        .incoming(20, callback.since_ms(), name)
                        .and_then(|rows| callback.send_new(rows))
                    {
                        eprintln!("callback：{err}");
                    }
                }
                let result = poll(
                    &api,
                    |part| session.send(part),
                    name,
                    &mut journal,
                    *mode == "run",
                );
                round_result(result, *mode == "run")?;
                if *mode == "once" {
                    break;
                }
                thread::sleep(Duration::from_secs(settings.poll_seconds));
            }
            Ok(())
        }
        _ => bail!("參數不符，請執行 --help"),
    }
}

fn state_dir(dir: Option<&str>) -> Result<PathBuf> {
    let path = match dir {
        Some(dir) => PathBuf::from(dir),
        None => env::current_exe()?
            .parent()
            .context("無法找到執行檔所在目錄")?
            .to_path_buf(),
    };
    ensure!(
        path.is_absolute() && path.is_dir(),
        "請指定已建立的絕對路徑私人目錄，不要用共用或 Git 目錄"
    );
    Ok(path)
}

fn dispatch_all(dir: &std::path::Path, config: &str, once: bool) -> Result<()> {
    let settings = Settings::parse_ini(config)?;
    ensure!(
        settings.service_url.starts_with("https://"),
        "派工服務須使用 HTTPS"
    );
    let stop = dir.join("stop");
    if stop.is_file() {
        return Ok(());
    }
    let api = WorkApi::new(&settings).map_err(|_| anyhow::anyhow!("無法建立派工連線"))?;
    let mut journal = Journal::open(&dir.join("jobs.jsonl"))?;
    let diagnostic = Diagnostics::at(dir);
    diagnostic.mark(None, "startup", "journal_ready");
    let sender = line::Dispatcher::open(&dir.join("session.json")).inspect_err(|_| {
        diagnostic.mark(None, "startup", "line_session_failed");
    })?;
    diagnostic.mark(None, "startup", "line_ready");
    let fallback_room = Settings::text_fallback_room_from_ini(config);
    println!("開始處理 API 發訊工單；依聊天室名稱精確比對，不廣播。");
    loop {
        if stop.is_file() {
            break;
        }
        let mut rooms = None;
        let result = poll_to(
            &api,
            |room| {
                if rooms.is_none() {
                    rooms = Some(sender.rooms()?);
                }
                let rooms = rooms.as_ref().expect("rooms initialized");
                if let Some(index) = unique_room(room, rooms.iter().map(|chat| chat.name())) {
                    Ok(Some(rooms[index].clone()))
                } else {
                    eprintln!("API 工單的群組不存在或撞名；保留工單，未發送。");
                    Ok(None)
                }
            },
            |chat, part| sender.send(chat, part, fallback_room.as_deref()),
            &mut journal,
            !once,
            Some(&diagnostic),
        );
        round_result(result, !once)?;
        if once {
            break;
        }
        let until = std::time::Instant::now();
        let interval = Duration::from_secs(settings.poll_seconds);
        while !stop.is_file() && until.elapsed() < interval {
            thread::sleep(Duration::from_millis(200).min(interval.saturating_sub(until.elapsed())));
        }
    }
    Ok(())
}

fn unique_room<'a>(name: &str, rooms: impl Iterator<Item = &'a str>) -> Option<usize> {
    if name.trim().is_empty() {
        return None;
    }
    let mut matches = rooms
        .enumerate()
        .filter(|(_, candidate)| *candidate == name);
    let first = matches.next()?.0;
    matches.next().is_none().then_some(first)
}

#[test]
fn queue_room_must_be_an_exact_unique_match() {
    assert_eq!(unique_room("甲群", ["乙群", "甲群"].into_iter()), Some(1));
    assert_eq!(unique_room("甲群", ["甲群", "甲群"].into_iter()), None);
    assert_eq!(unique_room("甲群", ["甲群 2"].into_iter()), None);
    assert_eq!(unique_room("", [""].into_iter()), None);
}

fn round_result(result: Result<()>, keep_running: bool) -> Result<()> {
    if keep_running {
        if let Err(err) = result {
            eprintln!("API 發訊本輪失敗：{err}；下輪再試。");
        }
        Ok(())
    } else {
        result
    }
}

fn poll(
    api: &WorkApi,
    mut send: impl FnMut(Part) -> Result<()>,
    room: &str,
    journal: &mut Journal,
    keep_running: bool,
) -> Result<()> {
    poll_to(
        api,
        |candidate| {
            ensure!(
                candidate == room,
                "派工不是本機指定的測試群；未發送、未回報"
            );
            Ok(Some(()))
        },
        |_, part| send(part),
        journal,
        keep_running,
        None,
    )
}

fn poll_to<T>(
    api: &WorkApi,
    mut resolve: impl FnMut(&str) -> Result<Option<T>>,
    mut send: impl FnMut(&T, Part) -> Result<()>,
    journal: &mut Journal,
    keep_running: bool,
    diagnostic: Option<&Diagnostics>,
) -> Result<()> {
    let work = api.get_work().map_err(|_| {
        if let Some(d) = diagnostic {
            d.mark(None, "queue", "request_failed");
        }
        anyhow::anyhow!("取派工失敗（詳細回應未記錄）")
    })?;
    if work.status != "OK" {
        if let Some(d) = diagnostic {
            d.mark(None, "queue", "not_ok");
        }
    }
    ensure!(work.status == "OK", "派工未回傳 OK");
    for job in work.data {
        let result = (|| -> Result<()> {
            ensure!(
                !job.id.is_empty()
                    && job.id.len() <= 128
                    && job
                        .id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
                "派工 ID 格式不符；未發送"
            );
            let mark = |stage, detail| {
                if let Some(d) = diagnostic {
                    d.mark(Some(&job.id), stage, detail);
                }
            };
            mark("queue", "claimed");
            let Some(target) =
                resolve(&job.room_name).inspect_err(|_| mark("room", "lookup_failed"))?
            else {
                mark("room", "not_unique");
                return Ok(());
            };
            if journal.status(&job.id) == Some(Outcome::Pending) {
                mark("journal", "pending_skip");
                bail!("工單 {} 發送結果不明；未重送，請先在群內核對", job.id);
            }
            if journal.status(&job.id) == Some(Outcome::Sent) {
                ack(api, &job.id, true, "200", diagnostic)?;
                return Ok(());
            }
            let data = if job.has_file() {
                match api.download_file(&job.file_uuid) {
                    Ok(bytes) => {
                        mark("attachment", "downloaded");
                        Some(bytes)
                    }
                    Err(_) => {
                        mark("attachment", "download_failed");
                        ack(api, &job.id, false, "402", diagnostic)?;
                        return Ok(());
                    }
                }
            } else {
                None
            };
            let parts = match plan(&job, data) {
                Ok(parts) => parts,
                Err(code) => {
                    mark("attachment", "validation_failed");
                    ack(api, &job.id, false, code, diagnostic)?;
                    return Ok(());
                }
            };
            journal
                .record(&job.id, Outcome::Pending)
                .inspect_err(|_| mark("journal", "pending_write_failed"))?;
            let total = parts.len();
            for (index, part) in parts.into_iter().enumerate() {
                let kind = match &part {
                    Part::Text(_) => "文字",
                    Part::Image(..) => "圖片",
                };
                let stage = if matches!(&part, Part::Image(..)) {
                    "image"
                } else {
                    "text"
                };
                mark(stage, "started");
                if let Err(cause) = send(&target, part) {
                    mark(stage, diagnostics::classify_send(&cause));
                    bail!(
                        "工單 {} 第 {}/{total} 段（{kind}）：{cause}；結果待核對，未回報成功、未重送",
                        job.id,
                        index + 1
                    );
                }
                mark(stage, "accepted");
            }
            journal
                .record(&job.id, Outcome::Sent)
                .inspect_err(|_| mark("journal", "sent_write_failed"))?;
            ack(api, &job.id, true, "200", diagnostic)?;
            Ok(())
        })();
        if let Err(err) = result {
            if !keep_running {
                return Err(err);
            }
            eprintln!("略過工單：{err}；繼續處理下一筆。");
        }
    }
    Ok(())
}

fn ack(
    api: &WorkApi,
    id: &str,
    ok: bool,
    code: &str,
    diagnostic: Option<&Diagnostics>,
) -> Result<()> {
    let result = api.update_work_status_checked(id, ok, code);
    if let Some(d) = diagnostic {
        let state = match &result {
            Ok(()) if ok => "accepted_success",
            Ok(()) => "accepted_failure",
            Err(_) => "not_confirmed",
        };
        d.mark(Some(id), "report", state);
    }
    result.map_err(|_| anyhow::anyhow!("工單 {id} 回報失敗；未自行重送訊息"))
}
