//! Images shown to the model (DEV-ESC-34): `orcharness.show`, the figures a cell
//! leaves open, the images of an MCP result. What is accepted is decided from
//! the bytes alone, never from what the kernel claims: format, size, and a
//! structure complete enough for a provider to read. An image the provider
//! refused would stay in the conversation and fail every request after it.
//!
//! The bytes reach the engine with the result of `run_code`, and the journal
//! keeps only their sha256 ([`ToolImage`] serializes without them).
pub use orcharness_kernel_frames::{MAX_IMAGE_BYTES, MAX_IMAGE_EDGE};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// Images attached to the result of one cell.
pub const MAX_IMAGES_PER_CELL: usize = 4;
/// Images attached to the results of one turn, cells and MCP results together.
pub const MAX_IMAGES_PER_TURN: usize = 10;
/// Longest side of an image the user joins to a message ([`ToolImage::joined`]), in
/// pixels. Not [`MAX_IMAGE_EDGE`], the size Claude reads unscaled that the kernel shrinks
/// cells' images to: the providers take larger images and downscale them themselves
/// (Anthropic up to 8000x8000 px, OpenAI to its detail budget), so a screenshot of a
/// high-density screen goes as it is. 3000 px, not 8000: past 20 images in one request,
/// earlier turns' included, Anthropic refuses larger ones, and 3000 px stays under that
/// limit on every platform (platform.claude.com/docs/en/build-with-claude/vision, "Request
/// limits").
pub const MAX_USER_IMAGE_EDGE: u32 = 3000;
/// Largest image the user joins to a message ([`ToolImage::joined`]), in bytes: 5 MB once
/// in base64, the per-image limit of Amazon Bedrock and Google-managed Vertex, the lowest a
/// provider sets (the Claude API takes 10 MB; same page, "Request limits"). Not
/// [`MAX_IMAGE_BYTES`], a cell's, which crosses the kernel's frame: a PNG screenshot is often
/// larger than 2 MiB.
pub const MAX_USER_IMAGE_BYTES: usize = 3_750_000;
/// Maximum encoded input before rescaling, independent of the model's limit.
pub const MAX_PASTE_BYTES: usize = 32 * 1024 * 1024;
const MAX_PASTE_EDGE: u32 = 16_384;
const MAX_PASTE_PIXELS: u64 = 40_000_000;
/// Longest label kept (a path, `figure 2`).
const LABEL_LIMIT: usize = 200;

/// The formats both providers read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    /// PNG raster image.
    Png,
    /// JPEG raster image.
    Jpeg,
    /// GIF raster image.
    Gif,
    /// WebP raster image.
    Webp,
}

impl ImageFormat {
    /// MIME type for the encoded image format.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    /// Extension used in the task's image storage path.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
        }
    }
}

/// An image checked for the model. Serialized, it is what the journal keeps.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolImage {
    /// Hexadecimal SHA-256 digest of the encoded image.
    pub sha256: String,
    /// Media type supplied when rendering the image.
    pub mime_type: &'static str,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Size of the encoded image in bytes.
    pub bytes: usize,
    /// What the cell showed: a path, `figure 2`, `mcp server/tool`.
    pub label: String,
    /// Detected image format retained in memory.
    #[serde(skip)]
    pub format: ImageFormat,
    /// Encoded image bytes shared between tool responses and storage.
    #[serde(skip)]
    pub data: Arc<[u8]>,
}

impl std::fmt::Debug for ToolImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolImage")
            .field("sha256", &self.sha256)
            .field("mime_type", &self.mime_type)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl ToolImage {
    /// Checks `data` against the limits; the error is for the model, in English.
    pub fn check(data: Vec<u8>, label: &str) -> Result<Self, String> {
        Self::verified(data, label, MAX_IMAGE_EDGE, MAX_IMAGE_BYTES).map_err(|refused| match refused {
            Refused::Incomplete => {
                "not a complete PNG, JPEG, GIF or WebP image: convert it to PNG before showing it"
                    .to_owned()
            }
            Refused::TooWide(width, height) => format!(
                "image of {width}x{height} px, over the {MAX_IMAGE_EDGE} px limit on its longest side: \
save it smaller (matplotlib: a lower dpi or figsize; Pillow: Image.thumbnail)"
            ),
            Refused::TooHeavy(bytes) => format!(
                "image of {bytes} bytes, over the {MAX_IMAGE_BYTES} bytes limit: save it smaller, or as JPEG"
            ),
        })
    }

    /// The one structure check of an image, its sniff included, whoever words the refusal.
    fn verified(data: Vec<u8>, label: &str, edge: u32, bytes: usize) -> Result<Self, Refused> {
        let (format, width, height) = sniff(&data).ok_or(Refused::Incomplete)?;
        if width.max(height) > edge {
            return Err(Refused::TooWide(width, height));
        }
        if data.len() > bytes {
            return Err(Refused::TooHeavy(data.len()));
        }
        let label: String = label.chars().take(LABEL_LIMIT).collect();
        Ok(Self {
            sha256: hex(&Sha256::digest(&data)),
            mime_type: format.mime(),
            width,
            height,
            bytes: data.len(),
            label,
            format,
            data: data.into(),
        })
    }

    /// An image the user joined to a message, from a `data:` URL, checked once at the RPC
    /// boundary against the same limits. The error is for the user and repeats
    /// nothing the client sent (the caller names the image). The type the
    /// URL claims must be one of the four formats, and the bytes decide which.
    pub fn from_data_url(url: &str, label: &str) -> Result<Self, String> {
        const UNREADABLE: &str = "unreadable, a base64 data: URL is expected";
        let (head, payload) = url
            .strip_prefix("data:")
            .and_then(|rest| rest.split_once(','))
            .ok_or(UNREADABLE)?;
        let mime = head.strip_suffix(";base64").ok_or(UNREADABLE)?;
        const KNOWN: [ImageFormat; 4] = [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::Webp,
        ];
        // The client's type is never repeated.
        if !KNOWN.iter().any(|format| format.mime() == mime) {
            return Err("unsupported type (PNG, JPEG, GIF or WebP expected)".into());
        }
        // Its base64 alone, before decoding: an oversized payload is refused unread.
        if payload.len() > MAX_PASTE_BYTES.div_ceil(3) * 4 {
            return Err(format!("more than {MAX_PASTE_BYTES} bytes"));
        }
        let data = decode_base64(payload).map_err(|_| "unreadable, invalid base64")?;
        Self::joined(data, label)
    }

    /// The bytes of an image the user joined to a message, checked against the limits of a
    /// joined image ([`MAX_USER_IMAGE_EDGE`]): at the RPC boundary, and again when a message
    /// waiting in line is read back. Fitting images keep their original bytes.
    pub fn joined(data: Vec<u8>, label: &str) -> Result<Self, String> {
        if data.len() > MAX_PASTE_BYTES {
            return Err(format!("more than {MAX_PASTE_BYTES} bytes"));
        }
        let data = fit_paste(&data).unwrap_or(data);
        Self::verified(data, label, MAX_USER_IMAGE_EDGE, MAX_USER_IMAGE_BYTES).map_err(|refused| {
            match refused {
                Refused::Incomplete => "not a complete PNG, JPEG, GIF or WebP image".to_owned(),
                Refused::TooWide(width, height) => format!(
                    "{width}x{height} px, over {MAX_USER_IMAGE_EDGE} px on its longest side"
                ),
                Refused::TooHeavy(bytes) => {
                    format!("{bytes} bytes, over the limit of {MAX_USER_IMAGE_BYTES} bytes")
                }
            }
        })
    }

    /// Encodes the image bytes for providers that accept a base64 tool result.
    pub fn base64(&self) -> String {
        encode_base64(&self.data)
    }

    /// `data:image/png;base64,…`, as Codex takes an image.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime_type, self.base64())
    }

    /// One line for the model: `figure 1 (800x600 PNG, 34 KB)`.
    pub fn describe(&self) -> String {
        format!(
            "{} ({}x{} {}, {} KB)",
            self.label,
            self.width,
            self.height,
            self.format.name(),
            self.bytes.div_ceil(1024)
        )
    }
}

/// Why an image does not pass ([`ToolImage::check`], [`ToolImage::from_data_url`]).
enum Refused {
    Incomplete,
    TooWide(u32, u32),
    TooHeavy(usize),
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Format and size of a complete image, or `None`. Cheap structure checks
/// only (no decoding): a truncated file is the likely failure, and it is caught.
pub fn sniff(data: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    let (format, width, height) = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(data)?
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        jpeg(data)?
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        gif(data)?
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        webp(data)?
    } else {
        return None;
    };
    (width > 0 && height > 0).then_some((format, width, height))
}

/// Decode only oversized user attachments. Preserve transparency and aspect
/// ratio. A failed or unsafe decode leaves the original for the size refusal.
fn fit_paste(data: &[u8]) -> Option<Vec<u8>> {
    use ::image::{ImageReader, Limits};
    use std::io::Cursor;

    let (_, width, height) = sniff(data)?;
    let edge = width.max(height);
    if (edge <= MAX_USER_IMAGE_EDGE && data.len() <= MAX_USER_IMAGE_BYTES)
        || edge > MAX_PASTE_EDGE
        || u64::from(width) * u64::from(height) > MAX_PASTE_PIXELS
    {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode().ok()?;
    if edge > MAX_USER_IMAGE_EDGE {
        image = image.thumbnail(MAX_USER_IMAGE_EDGE, MAX_USER_IMAGE_EDGE);
    }
    loop {
        let mut encoded = Cursor::new(Vec::new());
        if image.color().has_alpha() {
            image
                .write_to(&mut encoded, ::image::ImageFormat::Png)
                .ok()?;
        } else {
            ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 86)
                .encode_image(&image)
                .ok()?;
        }
        if encoded.get_ref().len() <= MAX_USER_IMAGE_BYTES {
            return Some(encoded.into_inner());
        }
        let next = image.width().max(image.height()) * 3 / 4;
        if next == 0 {
            return None;
        }
        image = image.thumbnail(next, next);
    }
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn be16(data: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?).into())
}

fn le16(data: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?).into())
}

fn le24(data: &[u8], at: usize) -> Option<u32> {
    let b = data.get(at..at + 3)?;
    Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
}

/// Chunks from IHDR to IEND, each within the file, and nothing after IEND.
fn png(data: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    if data.get(12..16)? != b"IHDR" || be32(data, 8)? != 13 {
        return None;
    }
    let (width, height) = (be32(data, 16)?, be32(data, 20)?);
    let mut at = 8;
    loop {
        let length = usize::try_from(be32(data, at)?).ok()?;
        let kind = data.get(at + 4..at + 8)?;
        let end = at.checked_add(12)?.checked_add(length)?;
        if end > data.len() {
            return None;
        }
        if kind == b"IEND" {
            return (end == data.len()).then_some((ImageFormat::Png, width, height));
        }
        at = end;
    }
}

/// A frame header before the scan, and the end marker last.
fn jpeg(data: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    let trimmed = data.len() - data.iter().rev().take_while(|b| **b == 0).count();
    if !data[..trimmed].ends_with(&[0xff, 0xd9]) {
        return None;
    }
    let mut at = 2;
    loop {
        if *data.get(at)? != 0xff {
            return None;
        }
        while *data.get(at)? == 0xff {
            at += 1;
        }
        let marker = *data.get(at)?;
        at += 1;
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        let length = usize::try_from(be16(data, at)?).ok()?;
        if length < 2 {
            return None;
        }
        let frame = matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
        if frame {
            let (height, width) = (be16(data, at + 3)?, be16(data, at + 5)?);
            return Some((ImageFormat::Jpeg, width, height));
        }
        if marker == 0xda || marker == 0xd9 {
            return None;
        }
        at += length;
    }
}

fn gif(data: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    (data.last() == Some(&0x3b)).then_some(())?;
    Some((ImageFormat::Gif, le16(data, 6)?, le16(data, 8)?))
}

/// The RIFF size matches the file, and its first chunk says the canvas size.
fn webp(data: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    let riff = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    if usize::try_from(riff).ok()?.checked_add(8)? != data.len() {
        return None;
    }
    let (width, height) = match data.get(12..16)? {
        b"VP8 " => {
            if data.get(23..26)? != [0x9d, 0x01, 0x2a] {
                return None;
            }
            (le16(data, 26)? & 0x3fff, le16(data, 28)? & 0x3fff)
        }
        b"VP8L" => {
            if *data.get(20)? != 0x2f {
                return None;
            }
            let bits = u32::from_le_bytes(data.get(21..25)?.try_into().ok()?);
            (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff))
        }
        b"VP8X" => (1 + le24(data, 24)?, 1 + le24(data, 27)?),
        _ => return None,
    };
    Some((ImageFormat::Webp, width, height))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding, as the providers and Python's `b64encode` write it.
pub fn encode_base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Strict: standard alphabet, padded, no whitespace.
pub fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64: its length is not a multiple of 4".into());
    }
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let quads = bytes.chunks(4);
    let last = quads.len().saturating_sub(1);
    for (index, quad) in quads.enumerate() {
        let padding = quad.iter().rev().take_while(|c| **c == b'=').count();
        if padding > 2 || (padding > 0 && index != last) {
            return Err("invalid base64: misplaced padding".into());
        }
        let mut n = 0u32;
        for (i, c) in quad.iter().enumerate() {
            let digit = if i >= 4 - padding {
                0
            } else {
                value(*c).ok_or("invalid base64: a character outside its alphabet")?
            };
            n = n << 6 | digit;
        }
        let decoded = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&decoded[..3 - padding]);
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Structurally complete, without decodable pixels. An oversized
    /// attachment like this cannot be resized and must still be refused.
    pub(crate) fn png_of(width: u32, height: u32) -> Vec<u8> {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], body: &[u8]| {
            data.extend_from_slice(&(body.len() as u32).to_be_bytes());
            data.extend_from_slice(kind);
            data.extend_from_slice(body);
            data.extend_from_slice(&[0; 4]);
        };
        let mut header = width.to_be_bytes().to_vec();
        header.extend_from_slice(&height.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(b"IHDR", &header);
        chunk(b"IDAT", &[0; 10]);
        chunk(b"IEND", &[]);
        data
    }

    #[test]
    fn base64_round_trips_and_refuses_what_is_not_strict() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            let text = encode_base64(data);
            assert_eq!(decode_base64(&text).unwrap(), data, "{text}");
        }
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(&[0xfb, 0xff]), "+/8=");
        assert!(decode_base64("Zm9").is_err());
        assert!(decode_base64("Zm9v\n").is_err());
        assert!(decode_base64("Zm=v").is_err());
        assert!(decode_base64("Zg==Zm9v").is_err());
        assert!(decode_base64("Z===").is_err());
        assert!(decode_base64("Zm-v").is_err());
    }

    #[test]
    fn png_size_comes_from_its_header_and_a_cut_file_is_refused() {
        let data = png_of(800, 600);
        assert_eq!(sniff(&data), Some((ImageFormat::Png, 800, 600)));
        assert_eq!(sniff(&data[..data.len() - 1]), None);
        let mut trailing = data.clone();
        trailing.push(0);
        assert_eq!(sniff(&trailing), None);
        assert_eq!(sniff(&png_of(0, 10)), None);
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n"), None);
    }

    #[test]
    fn jpeg_gif_and_webp_sizes_are_read() {
        // SOI, APP0 (length 4), SOF0 (height 300, width 400), SOS, EOI.
        let jpeg = [
            &[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00][..],
            &[
                0xff, 0xc0, 0x00, 0x0b, 0x08, 0x01, 0x2c, 0x01, 0x90, 0x01, 0x11, 0x00,
            ],
            &[0xff, 0xda, 0x00, 0x02, 0x12, 0xff, 0xd9],
        ]
        .concat();
        assert_eq!(sniff(&jpeg), Some((ImageFormat::Jpeg, 400, 300)));
        assert_eq!(sniff(&jpeg[..jpeg.len() - 2]), None);
        let mut padded = jpeg.clone();
        padded.extend_from_slice(&[0, 0]);
        assert_eq!(sniff(&padded), Some((ImageFormat::Jpeg, 400, 300)));
        // A scan before any frame header: no size.
        let no_frame = [&[0xff, 0xd8, 0xff, 0xda, 0x00, 0x02][..], &[0xff, 0xd9]].concat();
        assert_eq!(sniff(&no_frame), None);

        let gif = [&b"GIF89a"[..], &[0x20, 0x00, 0x10, 0x00], &[0; 6], &[0x3b]].concat();
        assert_eq!(sniff(&gif), Some((ImageFormat::Gif, 32, 16)));
        assert_eq!(sniff(&gif[..gif.len() - 1]), None);

        let webp = |chunk: &[u8], body: &[u8]| {
            let mut data = b"RIFF\0\0\0\0WEBP".to_vec();
            data.extend_from_slice(chunk);
            data.extend_from_slice(&(body.len() as u32).to_le_bytes());
            data.extend_from_slice(body);
            let size = (data.len() - 8) as u32;
            data[4..8].copy_from_slice(&size.to_le_bytes());
            data
        };
        let lossy = webp(
            b"VP8 ",
            &[0, 0, 0, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00],
        );
        assert_eq!(sniff(&lossy), Some((ImageFormat::Webp, 320, 240)));
        // 1 + 99 wide, 1 + 49 high.
        let bits: u32 = 99 | (49 << 14);
        let lossless = webp(b"VP8L", &[[0x2f].as_slice(), &bits.to_le_bytes()].concat());
        assert_eq!(sniff(&lossless), Some((ImageFormat::Webp, 100, 50)));
        let extended = webp(b"VP8X", &[0, 0, 0, 0, 0x1f, 0x03, 0x00, 0x0f, 0x00, 0x00]);
        assert_eq!(sniff(&extended), Some((ImageFormat::Webp, 800, 16)));
        assert_eq!(sniff(&lossy[..lossy.len() - 1]), None);
    }

    /// `png_of` grown to `bytes` with an ancillary chunk, still a complete PNG.
    fn png_weighing(bytes: usize) -> Vec<u8> {
        let mut data = png_of(2880, 1800);
        let end = data.len() - 12;
        let body = bytes - data.len() - 12;
        let mut chunk = (body as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXt");
        chunk.extend(std::iter::repeat_n(b'a', body));
        chunk.extend_from_slice(&[0; 4]);
        data.splice(end..end, chunk);
        data
    }

    #[test]
    fn a_joined_image_passes_up_to_3_75_mb_where_a_cell_s_stops_at_2_mib() {
        let three = png_weighing(3_000_000);
        assert_eq!(three.len(), 3_000_000);
        assert!(ToolImage::joined(three.clone(), "capture.png").is_ok());
        assert!(ToolImage::check(three.clone(), "figure 1").is_err());
        let url = format!("data:image/png;base64,{}", encode_base64(&three));
        assert!(ToolImage::from_data_url(&url, "capture.png").is_ok());
        assert!(ToolImage::joined(png_weighing(MAX_USER_IMAGE_BYTES), "capture.png").is_ok());
        assert_eq!(
            ToolImage::joined(png_weighing(3_760_000), "capture.png").unwrap_err(),
            "3760000 bytes, over the limit of 3750000 bytes"
        );
        let url = format!(
            "data:image/png;base64,{}",
            encode_base64(&png_weighing(3_760_000))
        );
        assert_eq!(
            ToolImage::from_data_url(&url, "capture.png").unwrap_err(),
            "3760000 bytes, over the limit of 3750000 bytes"
        );
    }

    #[test]
    fn a_real_5k_paste_is_downscaled_at_admission_while_cell_limits_stay_fixed() {
        let mut bytes = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgb8(5120, 2880)
            .write_to(&mut bytes, ::image::ImageFormat::Png)
            .unwrap();
        let data = bytes.into_inner();
        assert!(ToolImage::check(data.clone(), "cell").is_err());
        let url = format!("data:image/png;base64,{}", encode_base64(&data));
        let image = ToolImage::from_data_url(&url, "capture.png").unwrap();
        assert_eq!((image.width, image.height), (3000, 1688));
        assert!(image.bytes <= MAX_USER_IMAGE_BYTES);
        assert_eq!(image.label, "capture.png");
        assert_eq!(
            ToolImage::joined(image.data.to_vec(), &image.label).unwrap(),
            image
        );
        assert_eq!(MAX_IMAGE_EDGE, 1568);
    }

    #[test]
    fn a_heavy_paste_gets_reencoded_even_when_the_dimensions_fit() {
        let mut state = 0x3e9b_u32;
        let pixels = ::image::RgbImage::from_fn(1600, 900, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [r, g, b, _] = state.to_ne_bytes();
            ::image::Rgb([r, g, b])
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        pixels
            .write_to(&mut bytes, ::image::ImageFormat::Png)
            .unwrap();
        assert!(bytes.get_ref().len() > MAX_USER_IMAGE_BYTES);
        let image = ToolImage::joined(bytes.into_inner(), "photo").unwrap();
        assert_eq!((image.width, image.height), (1600, 900));
        assert!(image.bytes <= MAX_USER_IMAGE_BYTES);
        assert_eq!(image.mime_type, "image/jpeg");
    }

    #[test]
    fn a_screenshot_the_user_joins_passes_up_to_3000_px_where_a_cell_s_stops_at_1568() {
        // A 2880x1800 screenshot of a high-density screen, as pasted in orcli.
        let retina = ToolImage::joined(png_of(2880, 1800), "capture.png").unwrap();
        assert_eq!((retina.width, retina.height), (2880, 1800));
        assert!(ToolImage::check(png_of(2880, 1800), "figure 1").is_err());
        assert!(ToolImage::joined(png_of(3000, 20), "capture.png").is_ok());
        assert_eq!(
            ToolImage::joined(png_of(3001, 20), "capture.png").unwrap_err(),
            "3001x20 px, over 3000 px on its longest side"
        );
    }

    #[test]
    fn an_image_over_a_limit_or_of_another_format_is_refused_with_a_reason() {
        let image = ToolImage::check(png_of(1568, 20), "figure 1").unwrap();
        assert_eq!(
            (image.width, image.height, image.mime_type),
            (1568, 20, "image/png")
        );
        assert_eq!(image.sha256.len(), 64);
        assert!(image.describe().starts_with("figure 1 (1568x20 PNG, "));
        assert!(image
            .data_url()
            .starts_with("data:image/png;base64,iVBORw0KGgo"));
        let journaled = serde_json::to_value(&image).unwrap();
        assert_eq!(journaled["sha256"], image.sha256.as_str());
        assert!(journaled.get("data").is_none());

        let wide = ToolImage::check(png_of(1569, 20), "big.png").unwrap_err();
        assert!(
            wide.contains("1569x20") && wide.contains("1568 px"),
            "{wide}"
        );
        let mut heavy = png_of(10, 10);
        heavy.splice(33..33, {
            let mut chunk = ((MAX_IMAGE_BYTES) as u32).to_be_bytes().to_vec();
            chunk.extend_from_slice(b"tEXt");
            chunk.extend(std::iter::repeat_n(0u8, MAX_IMAGE_BYTES + 4));
            chunk
        });
        let error = ToolImage::check(heavy, "heavy.png").unwrap_err();
        assert!(error.contains("bytes limit"), "{error}");
        assert!(ToolImage::check(b"<svg/>".to_vec(), "a.svg")
            .unwrap_err()
            .contains("convert it to PNG"));
    }
}
