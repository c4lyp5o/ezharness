//! Pictures for models that can see: what is one, and what of it leaves this
//! machine. A picture goes along with a message for as long as the agent works
//! on it. In the history there is only its name.
use serde_json::{json, Value};

const MAX_BYTES: usize = 10 << 20;
/// The most that go along with one message.
pub const MAX: usize = 8;
/// Plugins show as many as a task takes, like a screen after every step. Past
/// `MAX` the older ones go, down to this many. Not one by one: each time, the
/// provider's cache of what came after them is lost.
pub const KEEP: usize = 3;

/// What kind of picture this is, if it's one that models take.
pub fn kind(b: &[u8]) -> Option<&'static str> {
    match b {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// A picture as models take it, without what doesn't show: phones note there
/// where it was taken. (Cameras don't make GIFs, so those go as they are.)
pub fn data_url(b: &[u8]) -> Result<String, String> {
    let kind = kind(b).ok_or("not a picture that can be shown (PNG, JPEG, WebP or GIF)")?;
    if b.len() > MAX_BYTES {
        return Err(format!("too big to look at ({} MB, at most {}). A smaller copy works", b.len() >> 20, MAX_BYTES >> 20));
    }
    let clean = match kind {
        "image/png" => png(b),
        "image/jpeg" => jpeg(b),
        "image/webp" => webp(b),
        _ => Some(b.to_vec()),
    };
    Ok(format!("data:{kind};base64,{}", base64(&clean.ok_or("the picture is damaged")?)))
}

/// How the gateway tells the agent about a file. [`sent`] looks for it.
pub fn note(path: &str, mime: &str, size: &str) -> String {
    format!("[The user sent a file: {path} ({}, {size})]", if mime.is_empty() { "unknown type" } else { mime })
}

/// The pictures that came with a message.
pub fn sent(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.strip_prefix("[The user sent a file: ")?.split_once(" (image/")).map(|(path, _)| path.to_string()).collect()
}

/// The messages for a request, and whether pictures go along: `shown`, by the
/// numbers in the messages. Without any, the model is told that it can't see them.
pub fn attach(msgs: &[Value], shown: Option<&[String]>) -> (Value, bool) {
    let mut any = false;
    let out = msgs.iter().map(|m| {
        let Some(numbers) = m["pictures"].as_array() else { return m.clone() };
        let mut m = m.clone();
        let text = m["content"].as_str().unwrap_or_default().to_string();
        m.as_object_mut().map(|o| o.remove("pictures"));
        let Some(shown) = shown else {
            m["content"] = json!(format!("{text}\n\n<system-reminder>You can't see the pictures here, because this model doesn't take any. Tell the user, and do without.</system-reminder>"));
            return m;
        };
        let gone = !numbers.is_empty() && numbers.iter().all(|n| n.as_u64().and_then(|n| shown.get(n as usize)).is_some_and(String::is_empty));
        if gone {
            m["content"] = json!("<system-reminder>An older picture was here. Get a new one if you need it.</system-reminder>");
            return m;
        }
        let mut parts = vec![json!({"type": "text", "text": text})];
        parts.extend(numbers.iter().filter_map(|n| shown.get(n.as_u64()? as usize)).filter(|url| !url.is_empty()).map(|url| json!({"type": "image_url", "image_url": {"url": url}})));
        any |= parts.len() > 1;
        m["content"] = json!(parts);
        m
    }).collect();
    (Value::Array(out), any)
}

/// The agent is done with these pictures.
pub fn forget(msgs: &mut [Value]) {
    for o in msgs.iter_mut().filter_map(Value::as_object_mut) {
        o.remove("pictures");
    }
}

/// Keep only the parts that make the picture, up to its end.
fn png(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.get(..8)?.to_vec();
    let mut i = 8;
    loop {
        let len = u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize;
        let part = b.get(i..i.checked_add(len)?.checked_add(12)?)?;
        i += part.len();
        let name = &part[4..8];
        if [b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT"].iter().any(|k| name == *k) {
            out.extend(part);
        }
        if name == b"IEND" {
            return Some(out);
        }
    }
}

fn jpeg(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0xff, 0xd8];
    let mut i = 2;
    loop {
        // Between the parts. Some are cut off, which still makes a picture.
        while b.get(i..i + 2) == Some(&[0xff, 0xff]) {
            i += 1;
        }
        let (Some(0xff), Some(&what)) = (b.get(i), b.get(i + 1)) else {
            return out.len().gt(&2).then_some(out);
        };
        if what == 0xd9 {
            out.extend([0xff, 0xd9]);
            return Some(out);
        }
        if matches!(what, 0x01 | 0xd0..=0xd7) {
            i += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([*b.get(i + 2)?, *b.get(i + 3)?]));
        let part = b.get(i..i + 2 + len).filter(|_| len >= 2)?;
        i += part.len();
        match what {
            0xe1 => out.extend(turned(part).into_iter().flatten()),
            0xe2 if part[4..].starts_with(b"ICC_PROFILE\0") => out.extend(part),
            0xe2..=0xed | 0xef | 0xfe => {}
            _ => out.extend(part),
        }
        if what == 0xda {
            // The picture itself, until something else starts.
            let from = i;
            while i < b.len() && !(b[i] == 0xff && b.get(i + 1).is_some_and(|n| !matches!(n, 0 | 0xd0..=0xd7))) {
                i += 1;
            }
            out.extend(&b[from..i]);
        }
    }
}

/// How the phone was held, as a part of its own: without it, the picture can
/// lie on its side.
fn turned(exif: &[u8]) -> Option<Vec<u8>> {
    let b = exif.get(4..)?.strip_prefix(b"Exif\0\0")?;
    let big = b.starts_with(b"MM");
    let num = |at: usize, n: usize| b.get(at..at.checked_add(n)?).map(|v| v.iter().enumerate().fold(0usize, |a, (k, x)| a | usize::from(*x) << (8 * if big { n - 1 - k } else { k })));
    let dir = num(4, 4)?;
    let at = (0..num(dir, 2)?).map(|k| dir + 2 + 12 * k).find(|at| num(*at, 2) == Some(0x0112))?;
    let way = u8::try_from(num(at + 8, 2)?).ok().filter(|w| (2..=8).contains(w))?;
    Some([&[0xff, 0xe1, 0, 34][..], b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0", &[way], &[0; 6]].concat())
}

fn webp(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.get(..12)?.to_vec();
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        let mut part = b.get(i..i.checked_add(8)?.checked_add(len)?)?.to_vec();
        i += part.len() + len % 2;
        if part.starts_with(b"EXIF") || part.starts_with(b"XMP ") {
            continue;
        }
        if part.starts_with(b"VP8X") {
            *part.get_mut(8)? &= !0x0c; // It says whether those are there.
        }
        out.extend(part);
        out.extend(vec![0; len % 2]);
    }
    let size = u32::try_from(out.len() - 8).ok()?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// None if it isn't base64.
pub fn unbase64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for chunk in text.chunks(4) {
        let mut n = 0;
        for c in chunk {
            n = n << 6 | u32::from(match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            });
        }
        if chunk.len() == 1 {
            return None;
        }
        n <<= 6 * (4 - chunk.len());
        out.extend(&n.to_be_bytes()[1..chunk.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(b: &[u8], what: &str) -> bool {
        b.windows(what.len()).any(|w| w == what.as_bytes())
    }

    #[test]
    fn base64_matches_reference() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        for b in [&b""[..], b"f", b"fo", b"foo", b"foobar\xff\0"] {
            assert_eq!(unbase64(&base64(b)).as_deref(), Some(b));
        }
        assert!(["Zg==x", "x", "Zm9v\nYmFy", "é"].iter().all(|t| unbase64(t).is_none()));
    }

    /// A JPEG that a phone could make. `SECRET` is what must not leave.
    fn photo() -> Vec<u8> {
        let part = |what: u8, body: &[u8]| [&[0xff, what][..], &(body.len() as u16 + 2).to_be_bytes(), body].concat();
        // Little-endian: how it was held (6), then something else.
        let exif = [&b"Exif\0\0II\x2a\0\x08\0\0\0\x02\0"[..], b"\x0f\x01\x02\0\x06\0\0\0\x26\0\0\0", b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0", b"\0\0\0\0SECRET place"].concat();
        [
            &[0xff, 0xd8][..], &part(0xe0, b"JFIF\0"), &part(0xe1, &exif), &part(0xe1, b"http://ns.adobe.com/xap SECRET"), &part(0xe2, b"MPF\0SECRET"), &part(0xe2, b"ICC_PROFILE\0colors"),
            &part(0xfe, b"SECRET"), &part(0xdb, b"table"), &part(0xda, b"scan"), &[1, 2, 0xff, 0, 3, 0xff, 0xd0, 4], &[0xff], &part(0xc4, b"more"), &part(0xed, b"SECRET"), &part(0xda, b"scan"), &[5, 6], &[0xff, 0xd9],
            b"SECRET film", &[0xff, 0xd8, 0xff, 0xe1],
        ].concat()
    }

    #[test]
    fn a_photo_does_not_say_where_it_was_taken() {
        let out = jpeg(&photo()).unwrap();
        assert!(!has(&out, "SECRET") && !has(&out, "adobe"), "{out:?}");
        for kept in ["JFIF", "ICC_PROFILE\0colors", "table", "scan", "more", "\u{1}\u{2}"] {
            assert!(has(&out, kept), "{kept}");
        }
        assert!(out.ends_with(&[5, 6, 0xff, 0xd9]));
        // But it does say how the phone was held, and that can be read again.
        let at = out.windows(2).position(|w| w == [0xff, 0xe1]).unwrap();
        let exif = &out[at..at + 36];
        assert_eq!((turned(exif).as_deref(), exif[29]), (Some(exif), 6));
        assert_eq!(jpeg(&out).unwrap(), out, "there's nothing more to take out");
        // Nothing that's broken makes it crash, or slip through.
        for n in 0..photo().len() {
            let cut = jpeg(&photo()[..n]).unwrap_or_default();
            assert!(!has(&cut, "SECRET"), "{n}");
        }

        let part = |name: &[u8], body: &[u8]| [&(body.len() as u32).to_be_bytes()[..], name, body, b"crc."].concat();
        let file = [&b"\x89PNG\r\n\x1a\n"[..], &part(b"IHDR", b"size"), &part(b"eXIf", b"SECRET"), &part(b"tEXt", b"SECRET"), &part(b"IDAT", b"dots"), &part(b"IEND", b""), b"SECRET"].concat();
        let out = png(&file).unwrap();
        assert!(!has(&out, "SECRET") && has(&out, "dots") && out.ends_with(b"IENDcrc."));
        assert_eq!(png(&file[..40]), None);

        let part = |name: &[u8], body: &[u8]| [name, &(body.len() as u32).to_le_bytes(), body, &vec![0; body.len() % 2]].concat();
        let file = [&b"RIFF\xff\0\0\0WEBP"[..], &part(b"VP8X", &[0x1c, 0, 0]), &part(b"VP8 ", b"dots"), &part(b"EXIF", b"SECRET!"), &part(b"XMP ", b"SECRET")].concat();
        let out = webp(&file).unwrap();
        assert!(!has(&out, "SECRET") && has(&out, "dots"));
        assert_eq!((out[4] as usize, out[20]), (out.len() - 8, 0x10));
    }

    #[test]
    fn knows_pictures() {
        assert_eq!([&b"\x89PNG\r\n\x1a\n.."[..], b"\xff\xd8\xff", b"GIF89a", b"RIFF....WEBP", b"RIFF....WAVE", b"hi", b""].map(kind), [Some("image/png"), Some("image/jpeg"), Some("image/gif"), Some("image/webp"), None, None, None]);
        assert!(data_url(b"GIF89a").unwrap().starts_with("data:image/gif;base64,R0lG"));
        assert!(data_url(b"hi").is_err() && data_url(b"\x89PNG\r\n\x1a\n").unwrap_err().contains("damaged"));
        assert!(data_url(&[&b"GIF89a"[..], &vec![0; MAX_BYTES]].concat()).unwrap_err().contains("too big"));
        let text = format!("look\n\n{}\n\n{}", note("inbox/a.jpg", "image/jpeg", "2 KB"), note("b.pdf", "", "1 KB"));
        assert_eq!(sent(&text), ["inbox/a.jpg"]);
        assert!(sent("I sent a file: x (image/png)").is_empty());
    }

    #[test]
    fn pictures_go_along_with_their_message() {
        let msgs = [json!({"role": "user", "content": "hi"}), json!({"role": "user", "content": "see", "pictures": [1, 7]})];
        let (out, any) = attach(&msgs, Some(&["a".into(), "b".into()]));
        assert!(any && out[0] == msgs[0]);
        assert_eq!(out[1], json!({"role": "user", "content": [{"type": "text", "text": "see"}, {"type": "image_url", "image_url": {"url": "b"}}]}));
        let old = json!({"role": "user", "content": "see", "pictures": [1]});
        let (out, any) = attach(&[msgs[0].clone(), old], Some(&["a".into(), String::new()]));
        assert!(!any && out[1]["content"].as_str().unwrap().contains("older picture"), "{out}");
        let (out, any) = attach(&msgs, None);
        assert!(!any && out[1]["content"].as_str().unwrap().contains("doesn't take any") && out[1].get("pictures").is_none());
        let mut msgs = msgs;
        forget(&mut msgs);
        assert_eq!(msgs[1], json!({"role": "user", "content": "see"}));
    }
}
