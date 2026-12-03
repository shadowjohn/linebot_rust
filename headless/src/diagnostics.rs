use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Diagnostics(PathBuf);

impl Diagnostics {
    pub fn at(dir: &Path) -> Self {
        Self(dir.join("listen.log"))
    }

    pub fn mark(&self, job: Option<&str>, stage: &'static str, detail: &'static str) {
        if self.append(job, stage, detail).is_err() {
            eprintln!("無法寫入 listen.log；繼續處理工單。");
        }
    }

    fn append(&self, job: Option<&str>, stage: &str, detail: &str) -> io::Result<()> {
        const LIMIT: u64 = 1024 * 1024;
        if self.0.metadata().is_ok_and(|m| m.len() >= LIMIT) {
            let old = self.0.with_extension("log.1");
            match fs::remove_file(&old) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            fs::rename(&self.0, old)?;
        }
        let id = job
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
            .unwrap_or("-");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let row = format!("unix={now} job={id} stage={stage} result={detail}\n");
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)?
            .write_all(row.as_bytes())
    }
}

pub fn classify_send(err: &anyhow::Error) -> &'static str {
    let description = err.to_string();
    if description.contains("E2eeUnsupported") {
        "e2ee_unsupported"
    } else if description.contains("逾時") {
        "timeout"
    } else if description.contains("本機授權狀態保存失敗") {
        "session_save_failed"
    } else {
        "line_error"
    }
}

#[test]
fn diagnostics_exposes_only_safe_fields() {
    let dir = std::env::temp_dir().join(format!("headless-diagnostic-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let diag = Diagnostics::at(&dir);
    fs::write(dir.join("listen.log"), vec![b'a'; 1024 * 1024]).unwrap();
    diag.mark(Some("bad\nidentifier"), "attachment", "failed");
    diag.mark(Some("438858"), "image", "timeout");
    let log = fs::read_to_string(dir.join("listen.log")).unwrap();
    assert_eq!(
        fs::metadata(dir.join("listen.log.1")).unwrap().len(),
        1024 * 1024
    );
    assert!(
        log.lines()
            .next()
            .unwrap()
            .contains("job=- stage=attachment result=failed")
    );
    assert!(
        log.lines()
            .nth(1)
            .unwrap()
            .contains("job=438858 stage=image result=timeout")
    );
    assert!(!log.contains("identifier"));
    fs::remove_file(dir.join("listen.log")).unwrap();
    fs::remove_file(dir.join("listen.log.1")).unwrap();
    fs::remove_dir(dir).unwrap();
}
