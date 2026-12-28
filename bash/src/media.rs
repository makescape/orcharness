//! The second tool (PRD 07): `view_media` shows the model an image file.
//! The file is read through the sandbox, so the model sees what `cat` of the
//! same path would see on every sandbox backend; the journal gets its path,
//! type, size and dimensions, never its bytes.

use crate::agent::Harness;
use crate::sandbox::{Sandbox, quote};
use serde_json::{Value, json};
use std::time::Duration;

pub const MAX_BYTES: usize = 3_750_000;
pub const MAX_SIDE: u32 = 3000;
/// Raw bytes read per call: their base64 (2 000 000 bytes) fits the 2 MiB capture of a command.
const CHUNK: usize = 1_500_000;

/// A checked image: its base64 and MIME type.
pub struct Image {
    pub data: String,
    pub media_type: &'static str,
}

pub fn description() -> String {
    format!(
        "Show an image file to you: PNG, JPEG, GIF or WebP, at most {MAX_BYTES} bytes and \
         {MAX_SIDE} px on its longest side. The path is read as bash sees it (relative to the \
         working directory, or absolute)."
    )
}

pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"path": {"type": "string", "description": "Path of the image file."}},
        "required": ["path"]
    })
}

impl Harness<'_> {
    /// One `view_media` call, counted as a tool call like `bash`. `None`: past
    /// `--max-tool-calls`, not run nor counted. Otherwise the image, or the
    /// error for the model.
    pub fn view_media(&mut self, input: &Value) -> Result<Option<Result<Image, String>>, String> {
        let cfg = self.cfg;
        if cfg
            .max_tool_calls
            .is_some_and(|max| self.totals.tool_calls >= max)
        {
            return Ok(None);
        }
        self.totals.tool_calls += 1;
        let turn = self.totals.turns;
        if cfg.stop_file.is_some() {
            self.write(json!({"turn": turn, "role": "tool_start", "path": input["path"]}))?;
        }
        let mut record =
            json!({"turn": turn, "role": "tool", "tool": "view_media", "path": input["path"]});
        let viewed = match input["path"].as_str() {
            Some(path) if !path.is_empty() => view(&mut self.sandbox, path),
            _ => Err("missing string field `path`".to_string()),
        };
        let viewed = match viewed {
            Ok((image, bytes, width, height)) => {
                record["media_type"] = json!(image.media_type);
                record["bytes"] = json!(bytes);
                record["width"] = json!(width);
                record["height"] = json!(height);
                Ok(image)
            }
            Err(e) => {
                let e = self.redactor.apply(&e);
                record["error"] = json!(e);
                Err(e)
            }
        };
        self.totals.tool_errors += viewed.is_err() as u32;
        record["is_error"] = json!(viewed.is_err());
        self.write(record)?;
        Ok(Some(viewed))
    }
}

/// Read and check `path` in the sandbox: the image, its size in bytes, width and height.
fn view(sandbox: &mut Sandbox, path: &str) -> Result<(Image, usize, u32, u32), String> {
    let (bytes, data) = read(sandbox, path)?;
    let (media_type, width, height) = check(&bytes)?;
    let image = Image { data, media_type };
    Ok((image, bytes.len(), width, height))
}

/// The file's bytes and their base64, read in chunks under the capture limit.
fn read(sandbox: &mut Sandbox, path: &str) -> Result<(Vec<u8>, String), String> {
    let mut run = |command: String| {
        let out = sandbox
            .exec(&command, Duration::from_secs(30))
            .map_err(|e| format!("could not read {path} in the sandbox: {e}"))?;
        if out.exit_code != Some(0) || out.dropped > 0 || !out.complete {
            return Err(format!("could not read {path}: {}", out.text.trim()));
        }
        Ok(out.text)
    };
    let f = quote(path);
    let size = run(format!(
        "[ -f {f} ] && [ -r {f} ] || {{ echo 'no readable file at this path'; exit 1; }}; wc -c < {f}"
    ))?;
    let size: usize = size
        .trim()
        .parse()
        .map_err(|_| format!("could not read the size of {path}: {size}"))?;
    if size > MAX_BYTES {
        return Err(format!(
            "{path} is {size} bytes, over the {MAX_BYTES}-byte limit of view_media"
        ));
    }
    let mut data = String::new();
    for offset in (0..size).step_by(CHUNK) {
        let start = offset + 1;
        data += run(format!(
            "tail -c +{start} {f} | head -c {CHUNK} | base64 -w0"
        ))?
        .trim();
    }
    let bytes = decode(&data).ok_or_else(|| format!("could not decode {path}"))?;
    if bytes.len() != size {
        return Err(format!("{path} changed while it was read"));
    }
    Ok((bytes, data))
}

pub fn decode(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in text.trim_end_matches('=').as_bytes() {
        acc = (acc << 6) | value(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// The type read from the bytes, then width and height read from the header, within the limits.
fn check(b: &[u8]) -> Result<(&'static str, u32, u32), String> {
    let (media_type, size) = if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("image/png", int(b, 16, 4, true).zip(int(b, 20, 4, true)))
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        ("image/gif", int(b, 6, 2, false).zip(int(b, 8, 2, false)))
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        ("image/webp", webp(b))
    } else if b.starts_with(&[0xFF, 0xD8]) {
        ("image/jpeg", jpeg(b))
    } else {
        return Err("not a PNG, JPEG, GIF or WebP image (type read from its bytes)".into());
    };
    let Some((width, height)) = size else {
        return Err(format!(
            "cannot read the dimensions of this {media_type} from its header"
        ));
    };
    if width.max(height) > MAX_SIDE {
        return Err(format!(
            "image is {width}x{height} px, over the {MAX_SIDE} px limit on its longest side"
        ));
    }
    Ok((media_type, width, height))
}

/// Unsigned integer of `len` bytes at `at`.
fn int(b: &[u8], at: usize, len: usize, big_endian: bool) -> Option<u32> {
    let bytes = b.get(at..at + len)?;
    let fold = |acc: u32, x: &u8| (acc << 8) | *x as u32;
    Some(if big_endian {
        bytes.iter().fold(0, fold)
    } else {
        bytes.iter().rev().fold(0, fold)
    })
}

fn webp(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8 " => Some((
            int(b, 26, 2, false)? & 0x3fff,
            int(b, 28, 2, false)? & 0x3fff,
        )),
        b"VP8L" => {
            let v = int(b, 21, 4, false)?;
            Some(((v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1))
        }
        b"VP8X" => Some((int(b, 24, 3, false)? + 1, int(b, 27, 3, false)? + 1)),
        _ => None,
    }
}

/// Walk the segments up to the first start-of-frame marker.
fn jpeg(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    loop {
        if *b.get(i)? != 0xFF {
            return None;
        }
        // Fill bytes before a marker.
        while *b.get(i + 1)? == 0xFF {
            i += 1;
        }
        match b[i + 1] {
            m @ 0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => {
                return Some((int(b, i + 7, 2, true)?, int(b, i + 5, 2, true)?));
            }
            0x01 | 0xD0..=0xD9 => i += 2,
            _ => i += 2 + int(b, i + 2, 2, true)? as usize,
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::sandbox;

    pub fn png(width: u32, height: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(width.to_be_bytes());
        b.extend(height.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    #[test]
    fn png_jpeg_gif_and_webp_are_recognised_with_their_size() {
        assert_eq!(check(&png(100, 50)), Ok(("image/png", 100, 50)));
        let mut gif = b"GIF89a".to_vec();
        gif.extend([0x2c, 0x01, 0x0a, 0x00]);
        assert_eq!(check(&gif), Ok(("image/gif", 300, 10)));
        // An APP0 segment before the start of frame (SOF2, progressive).
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB];
        jpg.extend([0xFF, 0xC2, 0x00, 0x11, 0x08, 0x00, 0x20, 0x00, 0x40]);
        assert_eq!(check(&jpg), Ok(("image/jpeg", 64, 32)));
        let riff = |chunk: &[u8], tail: &[u8]| {
            let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
            b.extend(chunk);
            b.extend(tail);
            b
        };
        let lossy = riff(
            b"VP8 ",
            &[0; 10]
                .iter()
                .chain(&[7, 0, 9, 0])
                .copied()
                .collect::<Vec<_>>(),
        );
        assert_eq!(check(&lossy), Ok(("image/webp", 7, 9)));
        // Lossless: 14-bit width - 1, then height - 1, after the 0x2f signature.
        let v: u32 = 99 | (49 << 14);
        let mut tail = vec![0, 0, 0, 0, 0x2f];
        tail.extend(v.to_le_bytes());
        assert_eq!(check(&riff(b"VP8L", &tail)), Ok(("image/webp", 100, 50)));
        let mut tail = vec![0; 8];
        tail.extend([0x0F, 0x0B, 0, 0x2B, 0x0B, 0]);
        assert_eq!(check(&riff(b"VP8X", &tail)), Ok(("image/webp", 2832, 2860)));
    }

    #[test]
    fn unknown_type_large_image_and_cut_header_are_refused() {
        let err = check(b"just text").unwrap_err();
        assert!(err.contains("PNG, JPEG, GIF or WebP"), "{err}");
        let err = check(&png(3001, 20)).unwrap_err();
        assert!(err.contains("3000 px limit"), "{err}");
        assert!(check(&png(3000, 3000)).is_ok());
        let err = check(&png(1, 1)[..18]).unwrap_err();
        assert!(err.contains("image/png"), "{err}");
    }

    fn sandbox_at(dir: &std::path::Path) -> Sandbox {
        let sock = dir.join("none.sock");
        let policy = Default::default();
        Sandbox::new(sandbox::Backend::None, dir, dir, &sock, "c", &policy, None).unwrap()
    }

    #[test]
    fn read_through_the_sandbox_joins_chunks_and_refuses_size_and_missing_files() {
        let dir = std::env::temp_dir().join(format!("lh-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut sb = sandbox_at(&dir);
        // More than one chunk, a size not divisible by 3.
        let mut big = png(10, 10);
        big.extend((0..CHUNK + 1000).map(|i| (i * 7 % 251) as u8));
        let path = dir.join("big.png");
        std::fs::write(&path, &big).unwrap();
        let (image, bytes, w, _) = view(&mut sb, path.to_str().unwrap()).ok().unwrap();
        assert_eq!((image.media_type, bytes, w), ("image/png", big.len(), 10));
        assert_eq!(decode(&image.data).unwrap(), big);
        std::fs::write(&path, vec![0; MAX_BYTES + 1]).unwrap();
        let err = read(&mut sb, path.to_str().unwrap()).unwrap_err();
        assert!(err.contains("3750000-byte limit"), "{err}");
        let err = read(&mut sb, "/nonexistent/x.png").unwrap_err();
        assert!(err.contains("no readable file"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
