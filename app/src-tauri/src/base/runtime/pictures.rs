//! Pictures sent as a model's own image input rather than text, and never as a path on this disk
//! (S-18: read in memory). Two kinds go through here:
//!
//! - a turn's attached pictures, for a conversation that cannot open a path
//!   ([`crate::runtime::providers::ModelRequest::pictures`] — a fork's attachment path fills it;
//!   the base's own turns send none yet);
//! - pictures a tool answers with ([`crate::runtime::toolhost::ToolOutcome::pictures`]), checked
//!   by the gate ([`bound_tool_pictures`]) and written by each path in its own form: an MCP
//!   `image` content item, an Anthropic image block inside the `tool_result`, or, for OpenAI-style
//!   servers and Ollama, one user message of pictures after the results.
//!
//! What a picture is comes from its bytes, never from a declared type: PNG, JPEG, GIF and WebP for
//! attachments, PNG and JPEG for tools. Their size in pixels is read from the header too — a file
//! whose header does not parse is not sent. Nothing is decoded or resized: a picture over a limit is
//! refused with a sentence that says what fits.
//!
//! The limits follow Anthropic's vision limits (checked 2026-12): 10 MB of base64 per image on the
//! Claude API, 8000×8000 px, and a stricter pixel limit once a request holds more than 20 images —
//! which is why a turn takes at most [`PICTURES_PER_TURN`]. A tool result is held tighter
//! ([`TOOL_PICTURES`], [`TOOL_PICTURE_BYTES`], [`TOOL_PICTURE_SIDE_PX`]): it rides along with every
//! request until the model has read it, and a tool that needs more pictures is better split.

use base64::Engine as _;

/// Pictures in one turn. Claude Code sends a conversation's earlier pictures again with every
/// request, and past 20 images in one request every image meets a stricter pixel limit.
pub const PICTURES_PER_TURN: usize = 10;

/// One picture's file, at most: 7 MiB is 9.8 MB of base64, under the API's 10 MB per image.
pub const PICTURE_BYTES: u64 = 7 * 1024 * 1024;

/// One turn's pictures together, at most (files, before base64).
pub const PICTURES_BYTES: u64 = 20 * 1024 * 1024;

/// The longest side a picture may have, in pixels.
pub const PICTURE_SIDE_PX: u32 = 8000;

/// The kinds taken, as the refusal sentences name them.
pub const KINDS: &str = "PNG·JPEG·GIF·WebP";

/// One picture, ready for a model: its media type (from its bytes) and its bytes in base64.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// The file's name, for the line the text gets ([`Picture::line`]). Never a path.
    pub name: String,
    pub media_type: &'static str,
    /// Standard base64, no line breaks.
    pub data: String,
}

impl Picture {
    /// Anthropic's image block — the Messages API's and Claude Code's stream-json input's.
    pub fn anthropic_block(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "image",
            "source": { "type": "base64", "media_type": self.media_type, "data": self.data },
        })
    }

    /// The OpenAI chat `image_url` part, with the picture as a data URL.
    pub fn openai_part(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "image_url",
            "image_url": { "url": format!("data:{};base64,{}", self.media_type, self.data) },
        })
    }

    /// The line the turn's text carries for this picture, so the model can tell the pictures apart
    /// by name and a later turn's history still says one was there.
    pub fn line(&self, n: usize) -> String {
        format!("[첨부 그림 {n}: {}]", self.name)
    }
}

/// The media type of a picture taken, from its first bytes; `None` for anything else.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Width and height in pixels, from the header of a picture [`sniff`] named; `None` when the
/// header does not parse.
pub fn dimensions(bytes: &[u8], media_type: &str) -> Option<(u32, u32)> {
    let be16 = |at: usize| Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as u32);
    let le16 = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as u32);
    let le24 = |at: usize| {
        let b = bytes.get(at..at + 3)?;
        Some(b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16)
    };
    match media_type {
        "image/png" => {
            if bytes.get(12..16)? != b"IHDR" {
                return None;
            }
            let w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
            let h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
            Some((w, h))
        }
        "image/gif" => Some((le16(6)?, le16(8)?)),
        "image/webp" => match bytes.get(12..16)? {
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            b"VP8L" => {
                if *bytes.get(20)? != 0x2F {
                    return None;
                }
                let b = bytes.get(21..25)?;
                let bits = u32::from_le_bytes(b.try_into().ok()?);
                Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
            }
            b"VP8 " => {
                if bytes.get(23..26)? != [0x9D, 0x01, 0x2A] {
                    return None;
                }
                Some((le16(26)? & 0x3FFF, le16(28)? & 0x3FFF))
            }
            _ => None,
        },
        "image/jpeg" => {
            // Segments from after SOI until a start-of-frame, which holds the size.
            let mut i = 2;
            loop {
                if *bytes.get(i)? != 0xFF {
                    return None;
                }
                let mut marker = *bytes.get(i + 1)?;
                while marker == 0xFF {
                    i += 1;
                    marker = *bytes.get(i + 1)?;
                }
                match marker {
                    // Markers with no length.
                    0x01 | 0xD0..=0xD8 => i += 2,
                    // End of image, or start of scan before any frame header.
                    0xD9 | 0xDA => return None,
                    // SOF0–SOF15, less DHT, JPG and DAC.
                    0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                        return Some((be16(i + 7)?, be16(i + 5)?));
                    }
                    _ => {
                        let len = be16(i + 2)? as usize;
                        if len < 2 {
                            return None;
                        }
                        i += 2 + len;
                    }
                }
            }
        }
        _ => None,
    }
}

/// `bytes` as a picture to send, or the sentence that says why not. `media_type` is [`sniff`]'s.
pub fn read(name: &str, media_type: &'static str, bytes: &[u8]) -> Result<Picture, String> {
    let (w, h) = dimensions(bytes, media_type)
        .filter(|(w, h)| *w > 0 && *h > 0)
        .ok_or_else(|| format!("{name}: 그림 파일이 손상되었거나 읽을 수 없습니다."))?;
    if w > PICTURE_SIDE_PX || h > PICTURE_SIDE_PX {
        return Err(format!(
            "{name}: 그림이 너무 큽니다({w}×{h} 픽셀). 가로·세로 {PICTURE_SIDE_PX} 픽셀까지 넣을 수 있습니다. 크기를 줄여서 보내세요."
        ));
    }
    if bytes.len() as u64 > PICTURE_BYTES {
        return Err(too_big(name));
    }
    Ok(Picture {
        name: name.to_string(),
        media_type,
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// The refusal of one picture file over [`PICTURE_BYTES`].
pub fn too_big(name: &str) -> String {
    format!(
        "{name}: 그림 파일이 너무 큽니다. 그림은 한 장에 {} MB 까지 넣을 수 있습니다. 크기를 줄여서 보내세요.",
        PICTURE_BYTES / (1024 * 1024)
    )
}

/// The refusal of a turn with more pictures than [`PICTURES_PER_TURN`], or more bytes of them than
/// [`PICTURES_BYTES`].
pub fn too_many() -> String {
    format!(
        "그림은 한 번에 {PICTURES_PER_TURN}장, 모두 합쳐 {} MB 까지 넣을 수 있습니다. 나눠서 보내세요.",
        PICTURES_BYTES / (1024 * 1024)
    )
}

/// Pictures in one tool result, at most; the rest are left out with a line saying so.
pub const TOOL_PICTURES: usize = 2;

/// One tool picture's file, at most.
pub const TOOL_PICTURE_BYTES: u64 = 4 * 1024 * 1024;

/// The longest side a tool picture may have, in pixels. A tool that shows a screen scales it down
/// first.
pub const TOOL_PICTURE_SIDE_PX: u32 = 4000;

/// `bytes` as a picture a tool answers with, or why not: PNG or JPEG by its bytes (a declared type
/// is never asked for), a header that parses, at most [`TOOL_PICTURE_SIDE_PX`] a side and
/// [`TOOL_PICTURE_BYTES`]. The reason is a short English clause for the model's result text.
pub fn tool_picture(bytes: &[u8]) -> Result<Picture, String> {
    let media_type = match sniff(bytes) {
        Some(kind @ ("image/png" | "image/jpeg")) => kind,
        _ => return Err("not a PNG or JPEG picture".into()),
    };
    let (w, h) = dimensions(bytes, media_type)
        .filter(|(w, h)| *w > 0 && *h > 0)
        .ok_or_else(|| "a picture whose header does not parse".to_string())?;
    if w > TOOL_PICTURE_SIDE_PX || h > TOOL_PICTURE_SIDE_PX {
        return Err(format!("{w}×{h} px, over {TOOL_PICTURE_SIDE_PX} px a side"));
    }
    if bytes.len() as u64 > TOOL_PICTURE_BYTES {
        return Err(format!("over {} MB", TOOL_PICTURE_BYTES / (1024 * 1024)));
    }
    Ok(Picture { name: String::new(), media_type, data: base64::engine::general_purpose::STANDARD.encode(bytes) })
}

/// Gate step 9 for pictures: what a host answered with, each checked again from its bytes (a host
/// may have built a [`Picture`] by hand) and at most [`TOOL_PICTURES`] kept, with one English line
/// for the result's text when any was left out.
pub fn bound_tool_pictures(pictures: Vec<Picture>) -> (Vec<Picture>, Option<String>) {
    let mut kept = Vec::new();
    let mut left_out = Vec::new();
    for picture in pictures {
        if kept.len() == TOOL_PICTURES {
            left_out.push(format!("more than {TOOL_PICTURES} in one result"));
            continue;
        }
        // Base64 is a third larger than the bytes: anything longer is over the cap before decoding.
        if picture.data.len() as u64 > TOOL_PICTURE_BYTES.div_ceil(3) * 4 {
            left_out.push(format!("over {} MB", TOOL_PICTURE_BYTES / (1024 * 1024)));
            continue;
        }
        match base64::engine::general_purpose::STANDARD.decode(picture.data.as_bytes()) {
            Ok(bytes) => match tool_picture(&bytes) {
                Ok(checked) => kept.push(checked),
                Err(why) => left_out.push(why),
            },
            Err(_) => left_out.push("not base64".into()),
        }
    }
    let line = (!left_out.is_empty()).then(|| {
        let count = left_out.len();
        left_out.dedup();
        format!("[{count} picture(s) from this tool were left out: {}.]", left_out.join("; "))
    });
    (kept, line)
}

/// The line a tool result's text gets for each picture that goes with it — so a later request,
/// and a later turn, which carry the text but not the picture, still say one was there.
pub fn tool_picture_line(n: usize, picture: &Picture) -> String {
    let kind = if picture.media_type == "image/png" { "PNG" } else { "JPEG" };
    format!("[Picture {n} of this result ({kind}) is attached for the next reply only; it is not kept in the conversation.]")
}

/// The line a tool result's text gets in place of its pictures when the model cannot see pictures.
pub fn tool_pictures_dropped(count: usize) -> String {
    format!("[This tool also returned {count} picture(s), left out: this model cannot see pictures.]")
}

/// For tests: a PNG header of `w`×`h` (signature and IHDR — enough for [`sniff`] and
/// [`dimensions`]).
#[cfg(test)]
pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(w: u16, h: u16) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8];
        // An APP0 segment first, then a fill byte, then SOF2 (progressive).
        b.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        b.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        b.extend_from_slice(&[0xFF, 0xFF, 0xC2, 0x00, 0x11, 0x08]);
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        b
    }

    fn gif(w: u16, h: u16) -> Vec<u8> {
        let mut b = b"GIF89a".to_vec();
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&[0, 0, 0]);
        b
    }

    fn webp(chunk: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
        b.extend_from_slice(chunk);
        b.extend_from_slice(&(body.len() as u32).to_le_bytes());
        b.extend_from_slice(body);
        b
    }

    #[test]
    fn the_kind_is_read_from_the_bytes() {
        assert_eq!(sniff(&png(1, 1)), Some("image/png"));
        assert_eq!(sniff(&jpeg(1, 1)), Some("image/jpeg"));
        assert_eq!(sniff(&gif(1, 1)), Some("image/gif"));
        assert_eq!(sniff(&webp(b"VP8X", &[0; 10])), Some("image/webp"));
        // Negative controls: a text that names a kind, an audio RIFF, a truncated signature.
        assert_eq!(sniff(b"PNG image"), None);
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVEfmt "), None);
        assert_eq!(sniff(b"\x89PNG"), None);
        assert_eq!(sniff(b""), None);
    }

    #[test]
    fn the_size_is_read_from_each_header() {
        assert_eq!(dimensions(&png(1440, 900), "image/png"), Some((1440, 900)));
        assert_eq!(dimensions(&jpeg(640, 480), "image/jpeg"), Some((640, 480)));
        assert_eq!(dimensions(&gif(32, 16), "image/gif"), Some((32, 16)));
        // VP8X: 24-bit width-1 and height-1.
        let mut x = vec![0u8; 4];
        x.extend_from_slice(&[0xFF, 0x03, 0x00, 0xFF, 0x01, 0x00]);
        assert_eq!(dimensions(&webp(b"VP8X", &x), "image/webp"), Some((1024, 512)));
        // VP8L: signature, then 14-bit width-1 and height-1.
        let bits: u32 = 99 | (49 << 14);
        let mut l = vec![0x2F];
        l.extend_from_slice(&bits.to_le_bytes());
        assert_eq!(dimensions(&webp(b"VP8L", &l), "image/webp"), Some((100, 50)));
        // VP8: frame tag, start code, 14-bit width and height.
        let mut v = vec![0, 0, 0, 0x9D, 0x01, 0x2A];
        v.extend_from_slice(&300u16.to_le_bytes());
        v.extend_from_slice(&200u16.to_le_bytes());
        assert_eq!(dimensions(&webp(b"VP8 ", &v), "image/webp"), Some((300, 200)));
        // Negative controls: cut short, a JPEG that reaches its scan with no frame, a bad IHDR.
        assert_eq!(dimensions(&png(10, 10)[..20], "image/png"), None);
        assert_eq!(dimensions(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2], "image/jpeg"), None);
        let mut bad = png(10, 10);
        bad[12] = b'X';
        assert_eq!(dimensions(&bad, "image/png"), None);
        assert_eq!(dimensions(&webp(b"VP8L", &[0x00, 0, 0, 0, 0]), "image/webp"), None);
    }

    /// A tool picture is PNG or JPEG by its bytes, within its own caps; the gate's check keeps two,
    /// checks each again from its bytes, and says what it left out.
    #[test]
    fn tool_pictures_are_checked_from_their_bytes_and_capped() {
        let picture = tool_picture(&png(1600, 1000)).unwrap();
        assert_eq!(picture.media_type, "image/png");
        assert_eq!(tool_picture(&jpeg(640, 480)).unwrap().media_type, "image/jpeg");
        assert!(tool_picture(&png(4000, 4000)).is_ok(), "the limit itself fits");
        assert!(tool_picture(&png(4001, 10)).unwrap_err().contains("4001×10"));
        assert!(tool_picture(&gif(10, 10)).unwrap_err().contains("PNG or JPEG"), "GIF is not taken from a tool");
        assert!(tool_picture(b"<svg/>").is_err());
        assert!(tool_picture(&png(0, 10)).unwrap_err().contains("header"));
        let mut heavy = png(10, 10);
        heavy.resize(TOOL_PICTURE_BYTES as usize + 1, 0);
        assert!(tool_picture(&heavy).unwrap_err().contains("4 MB"));

        // Three good ones: two kept, one left out with a line.
        let (kept, line) = bound_tool_pictures(vec![picture.clone(), picture.clone(), picture.clone()]);
        assert_eq!(kept, vec![picture.clone(), picture.clone()]);
        assert!(line.unwrap().contains("more than 2"));
        // A hand-built one that lies about its type is checked from its bytes; one that is not a
        // picture, or not base64, is left out.
        let lying = Picture { name: String::new(), media_type: "image/jpeg", data: picture.data.clone() };
        let gif = Picture { name: String::new(), media_type: "image/png", data: base64::engine::general_purpose::STANDARD.encode(gif(2, 2)) };
        let garbage = Picture { name: String::new(), media_type: "image/png", data: "%%%".into() };
        let (kept, line) = bound_tool_pictures(vec![lying, gif, garbage]);
        assert_eq!(kept, vec![picture.clone()], "the type comes from the bytes");
        let line = line.unwrap();
        assert!(line.starts_with("[2 picture(s)") && line.contains("not a PNG or JPEG") && line.contains("not base64"), "{line}");
        // Negative control: nothing to say about none.
        assert_eq!(bound_tool_pictures(Vec::new()), (Vec::new(), None));
        assert!(tool_picture_line(1, &picture).contains("Picture 1 of this result (PNG)"));
    }

    #[test]
    fn a_picture_becomes_base64_blocks_and_over_a_limit_is_refused() {
        let bytes = png(800, 600);
        let picture = read("화면.png", "image/png", &bytes).unwrap();
        assert_eq!(picture.data, base64::engine::general_purpose::STANDARD.encode(&bytes));
        assert_eq!(
            picture.anthropic_block(),
            serde_json::json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": picture.data } })
        );
        assert_eq!(picture.openai_part()["image_url"]["url"], format!("data:image/png;base64,{}", picture.data));
        assert_eq!(picture.line(2), "[첨부 그림 2: 화면.png]");

        let wide = read("넓은.png", "image/png", &png(8001, 10)).unwrap_err();
        assert!(wide.contains("8001×10") && wide.contains("8000 픽셀"), "{wide}");
        assert!(read("끝.png", "image/png", &png(8000, 8000)).is_ok(), "the limit itself fits");
        let broken = read("깨진.png", "image/png", &png(0, 10)).unwrap_err();
        assert!(broken.contains("손상"), "{broken}");
        let mut heavy = png(10, 10);
        heavy.resize(PICTURE_BYTES as usize + 1, 0);
        let heavy = read("무거운.png", "image/png", &heavy).unwrap_err();
        assert!(heavy.contains("7 MB"), "{heavy}");
        assert!(too_many().contains("10장") && too_many().contains("20 MB"));
    }
}
