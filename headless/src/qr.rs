use anyhow::Result;
use qrcode::{Color, QrCode};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub struct QrFile {
    path: PathBuf,
    published: AtomicBool,
}

impl QrFile {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("pic.png"),
            published: AtomicBool::new(false),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write_png(&self, value: &[u8]) -> Result<()> {
        let temp = self
            .path
            .with_file_name(format!("login-qr-{}.tmp", std::process::id()));
        let file = File::create_new(&temp)?;
        let result = (|| {
            let mut out = BufWriter::new(file);
            encode_png(&mut out, value)?;
            out.flush()?;
            drop(out);
            fs::rename(&temp, &self.path)?;
            self.published.store(true, Ordering::Relaxed);
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

impl Drop for QrFile {
    fn drop(&mut self) {
        if self.published.load(Ordering::Relaxed) && fs::remove_file(&self.path).is_err() {
            eprintln!("未能移除暫存 QR 圖檔，請關閉檢視器後刪除。");
        }
    }
}

fn encode_png(out: impl Write, value: &[u8]) -> Result<()> {
    let code = QrCode::new(value)?;
    const SCALE: usize = 8;
    const BORDER: usize = 4;
    let side = (code.width() + 2 * BORDER) * SCALE;
    let mut pixels = vec![255u8; side * side];
    for y in 0..code.width() {
        for x in 0..code.width() {
            if code[(x, y)] == Color::Dark {
                for iy in (y + BORDER) * SCALE..(y + BORDER + 1) * SCALE {
                    let left = iy * side + (x + BORDER) * SCALE;
                    pixels[left..left + SCALE].fill(0);
                }
            }
        }
    }
    let mut encoder = png::Encoder::new(out, side as u32, side as u32);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn replaces_pic_only_after_success_and_cleans_up() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("linebot-qr-{}-{unique}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let qr = QrFile::new(&dir);
        let path = qr.path().to_owned();
        assert_eq!(path.file_name().unwrap(), "pic.png");
        fs::write(&path, b"old image").unwrap();
        assert!(qr.write_png(&vec![b'x'; 10_000]).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old image");
        qr.write_png(b"synthetic test").unwrap();
        assert!(fs::read(&path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        drop(qr);
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn synthetic_png_preserves_all_modules_and_quiet_zone() {
        let sample = b"https://example.invalid/local-qr-test";
        let code = QrCode::new(sample).unwrap();
        let mut bytes = Vec::new();
        encode_png(&mut bytes, sample).unwrap();
        let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        let side = (code.width() + 8) * 8;
        assert_eq!((info.width, info.height), (side as u32, side as u32));
        for (y, row) in pixels.chunks_exact(side).enumerate() {
            for (x, &pixel) in row.iter().enumerate() {
                let (x, y) = (x / 8, y / 8);
                let dark = (4..4 + code.width()).contains(&x)
                    && (4..4 + code.width()).contains(&y)
                    && code[(x - 4, y - 4)] == Color::Dark;
                assert_eq!(pixel, if dark { 0 } else { 255 });
            }
        }
    }
}
