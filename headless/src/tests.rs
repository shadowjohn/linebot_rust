#[test]
fn plans_existing_text_and_picture_contract() {
    let job: linebot_rust::models::WorkItem = serde_json::from_str(
        r#"{"id":"1003","room_name":"test","message":"Hello","file_uuid":"pic","file_subname":"png"}"#,
    ).unwrap();
    let image = b"\x89PNG\r\n\x1a\n".to_vec();
    let parts = super::plan(&job, Some(image.clone())).unwrap();
    assert_eq!(
        parts,
        vec![
            crate::delivery::Part::Image(image, "image.png".into()),
            crate::delivery::Part::Text("Hello".into())
        ]
    );
}

#[test]
fn bad_image_is_rejected_before_any_text_is_sent() {
    let job: linebot_rust::models::WorkItem = serde_json::from_str(
        r#"{"id":"1003","room_name":"test","message":"Hello","file_uuid":"pic","file_subname":"png"}"#,
    ).unwrap();
    assert_eq!(
        super::plan(&job, Some(b"not a PNG".to_vec())).unwrap_err(),
        "402"
    );
}

#[test]
fn journal_never_resends_a_pending_or_delivered_job() {
    let root = std::env::temp_dir().join(format!("linebot-headless-test-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let p = root.join("journal");
    let mut journal = super::Journal::open(&p).unwrap();
    journal.record("1003", super::Outcome::Pending).unwrap();
    journal.record("1004", super::Outcome::Sent).unwrap();
    drop(journal);
    let journal = super::Journal::open(&p).unwrap();
    assert_eq!(journal.status("1003"), Some(super::Outcome::Pending));
    assert_eq!(journal.status("1004"), Some(super::Outcome::Sent));
    drop(journal);
    std::fs::remove_file(&p).unwrap();
    std::fs::remove_dir(&root).unwrap();
}

#[test]
fn legacy_dispatcher_contract_with_local_http_and_no_line() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let expected = [
            "getWork",
            "getFile",
            "updateWorkStatus",
            "getWork",
            "updateWorkStatus",
        ];
        for (i, mode) in expected.iter().enumerate() {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut temp = [0; 512];
            while !request.ends_with(b"\r\n\r\n") {
                let count = stream.read(&mut temp).unwrap();
                assert!(count > 0 && request.len() < 8192);
                request.extend(&temp[..count]);
            }
            let request = std::str::from_utf8(&request).unwrap();
            let first = request.lines().next().unwrap();
            assert!(first.contains(&format!("mode={mode}")));
            let (status, body): (_, &[u8]) = match i {
                0 | 3 => ("200 OK", br#"{"status":"OK","data":[{"id":"42","room_name":"test","message":"Hello","file_uuid":"pic","file_subname":"png"}]}"#),
                1 => {
                    assert!(first.contains("file_uuid=pic"));
                    ("200 OK", b"\x89PNG\r\n\x1a\n")
                },
                2 | 4 => {
                    assert!(first.contains("id=42") && first.contains("is_ok=1") && first.contains("error_code=200"));
                    ("200 OK", if i == 2 { br#"{"status":"NO"}"# } else { br#"{"status":"OK"}"# })
                },
                _ => unreachable!(),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        }
    });

    let settings = linebot_rust::config::Settings::parse_ini(&format!(
        "[Settings]\nSERVICE_URL={origin}\nBOT_TOKEN=synthetic-only\n"
    ))
    .unwrap();
    let api = linebot_rust::work_api::WorkApi::new(&settings).unwrap();
    let root =
        std::env::temp_dir().join(format!("linebot-headless-contract-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let p = root.join("jobs.jsonl");
    let mut journal = super::Journal::open(&p).unwrap();
    let mut sent = Vec::new();
    let diagnostic = super::diagnostics::Diagnostics::at(&root);
    let result = super::poll_to(
        &api,
        |room| {
            assert_eq!(room, "test");
            Ok(Some(()))
        },
        |_, part| {
            sent.push(part);
            Ok(())
        },
        &mut journal,
        false,
        Some(&diagnostic),
    );
    let diagnostics = std::fs::read_to_string(root.join("listen.log")).unwrap();
    for marker in [
        "job=42 stage=attachment result=downloaded",
        "job=42 stage=image result=accepted",
        "job=42 stage=text result=accepted",
        "job=42 stage=report result=not_confirmed",
    ] {
        assert!(diagnostics.contains(marker));
    }
    assert!(!diagnostics.contains("Hello") && !diagnostics.contains("synthetic-only"));
    std::fs::remove_file(root.join("listen.log")).unwrap();
    assert!(result.is_err());
    assert_eq!(sent.len(), 2);
    assert_eq!(journal.status("42"), Some(super::Outcome::Sent));
    drop(journal);
    let mut journal = super::Journal::open(&p).unwrap();
    super::poll(
        &api,
        |_| panic!("已送成功不得重送"),
        "test",
        &mut journal,
        false,
    )
    .unwrap();
    worker.join().unwrap();
    drop(journal);
    std::fs::remove_file(&p).unwrap();
    std::fs::remove_dir(&root).unwrap();
}

#[test]
fn long_running_queue_skips_uncertain_delivery_and_sends_following_item() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let stub = thread::spawn(move || {
        for mode in ["getWork", "updateWorkStatus", "getWork", "updateWorkStatus"] {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut data = Vec::new();
            while !data.ends_with(b"\r\n\r\n") {
                let mut buf = [0u8; 512];
                let n = conn.read(&mut buf).unwrap();
                assert!(n > 0 && data.len() < 8192);
                data.extend_from_slice(&buf[..n]);
            }
            let request = std::str::from_utf8(&data).unwrap().lines().next().unwrap();
            assert!(request.contains(&format!("mode={mode}")));
            let body = if mode == "getWork" {
                r#"{"status":"OK","data":[{"id":"first","room_name":"test","message":"ambiguous"},{"id":"next","room_name":"test","message":"normal"}]}"#
            } else {
                assert!(request.contains("id=next") && request.contains("is_ok=1"));
                r#"{"status":"OK"}"#
            };
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let settings = linebot_rust::config::Settings::parse_ini(&format!(
        "[Settings]\nSERVICE_URL={url}\nBOT_TOKEN=synthetic-only\n"
    ))
    .unwrap();
    let api = linebot_rust::work_api::WorkApi::new(&settings).unwrap();
    let p = std::env::temp_dir().join(format!("linebot-uncertain-{}.jsonl", std::process::id()));
    let mut journal = super::Journal::open(&p).unwrap();
    let mut attempted = Vec::new();
    for _ in 0..2 {
        super::poll(
            &api,
            |part| {
                let super::Part::Text(text) = part else {
                    panic!("unexpected attachment");
                };
                attempted.push(text.clone());
                if text == "ambiguous" {
                    anyhow::bail!("simulated disconnect");
                }
                Ok(())
            },
            "test",
            &mut journal,
            true,
        )
        .unwrap();
    }
    assert_eq!(attempted, ["ambiguous", "normal"]);
    assert_eq!(journal.status("first"), Some(super::Outcome::Pending));
    assert_eq!(journal.status("next"), Some(super::Outcome::Sent));
    assert!(super::round_result(Err(anyhow::anyhow!("offline")), true).is_ok());
    stub.join().unwrap();
    drop(journal);
    std::fs::remove_file(p).unwrap();
}
