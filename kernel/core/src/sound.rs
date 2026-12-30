//! A sound the user joined to a message, for the models that listen.

use crate::image::encode_base64;

#[path = "../../../shared/sound.rs"]
mod format;

/// The bytes the user sent, never read again from the task folder: a command may write there.
#[derive(Clone, PartialEq, Eq)]
pub struct Sound {
    media_type: &'static str,
    bytes: Vec<u8>,
}

impl Sound {
    /// `None` when the file is not a sound a model may be given.
    pub fn of(name: &str, bytes: &[u8]) -> Option<Self> {
        format::media_type(name, bytes).map(|media_type| Self {
            media_type,
            bytes: bytes.to_vec(),
        })
    }

    /// `data:audio/wav;base64,…`, as Codex takes a sound.
    pub fn data_url(&self) -> String {
        let data = encode_base64(&self.bytes);
        format!("data:{};base64,{data}", self.media_type)
    }
}

/// What was said stays out of a log.
impl std::fmt::Debug for Sound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sound({}, {} bytes)", self.media_type, self.bytes.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sound_is_told_by_its_name_and_its_first_bytes() {
        let wav = b"RIFF\x04\0\0\0WAVE";
        let media = |name: &str, bytes: &[u8]| Sound::of(name, bytes).map(|sound| sound.media_type);
        assert_eq!(media("recording.WAV", wav), Some("audio/wav"));
        assert_eq!(media("a.mp3", b"ID3\x04"), Some("audio/mpeg"));
        assert_eq!(media("a.mp3", &[0xff, 0xfb, 0x90]), Some("audio/mpeg"));
        assert_eq!(media("a.m4a", b"\0\0\0\x1cftypM4A "), Some("audio/mp4"));
        assert_eq!(media("a.ogg", b"OggS\0"), Some("audio/ogg"));
        assert_eq!(
            media("a.webm", &[0x1a, 0x45, 0xdf, 0xa3]),
            Some("audio/webm")
        );
        // A text renamed, an empty file, another kind of file, no extension.
        for (name, bytes) in [
            ("a.wav", &b"OPENSSH PRIVATE KEY"[..]),
            ("a.wav", b""),
            ("a.mp3", b"RIFF"),
            ("a.txt", wav),
            ("wav", wav),
        ] {
            assert_eq!(media(name, bytes), None, "{name}");
        }
        let sound = Sound::of("a.wav", wav).unwrap();
        assert_eq!(sound.data_url(), "data:audio/wav;base64,UklGRgQAAABXQVZF");
        assert_eq!(format!("{sound:?}"), "Sound(audio/wav, 12 bytes)");
    }
}
