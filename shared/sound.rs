/// The media type of `name` when it is a sound a model may be given, and `bytes` start as that
/// format does: a provider would refuse the whole message for another file.
pub fn media_type(name: &str, bytes: &[u8]) -> Option<&'static str> {
    let (_, extension) = name.rsplit_once('.')?;
    let at = |from: usize, mark: &[u8]| bytes.get(from..from + mark.len()) == Some(mark);
    let (media, starts) = match extension.to_ascii_lowercase().as_str() {
        "wav" => ("audio/wav", at(0, b"RIFF") && at(8, b"WAVE")),
        "mp3" => {
            let frame = matches!(bytes, [0xff, second, ..] if second & 0xe0 == 0xe0);
            ("audio/mpeg", at(0, b"ID3") || frame)
        }
        "m4a" => ("audio/mp4", at(4, b"ftyp")),
        "ogg" => ("audio/ogg", at(0, b"OggS")),
        "webm" => ("audio/webm", at(0, &[0x1a, 0x45, 0xdf, 0xa3])),
        _ => return None,
    };
    starts.then_some(media)
}
