//! Inline data-URL images from a Relay message body, materialized for the
//! agent prompt.
//!
//! The web composer embeds pasted/dropped screenshots as Markdown data URLs
//! (`![alt](data:image/png;base64,...)`) so the feed can render them without a
//! blob store. Pasting megabytes of base64 into an LLM prompt wastes context
//! and hides the pixels, so the loop decodes each raster image once into the
//! agent's scratch directory and replaces the Markdown with a short path note
//! the agent can read with its image-capable file tool.

use std::fs;
use std::path::{Path, PathBuf};

/// Mirrors the composer's per-image raw cap (`web/src/lib/composer-images.ts`).
pub const MAX_IMAGE_BYTES: usize = 512 * 1024;
/// Raw cap plus base64 expansion and alt text; larger payloads are still stripped.
const MAX_IMAGE_DATA_URL: usize = 800 * 1024;
/// More than four images per message are unusual; bound file writes per prompt.
const MAX_EXTRACTED_IMAGES: usize = 8;

#[derive(Debug, Clone)]
pub struct Materialized {
    pub body: String,
    pub files: Vec<PathBuf>,
}

/// Replace inline raster-image data URLs with compact notes, writing decoded
/// images under `scratch_dir` when provided. Non-image Markdown and unsupported
/// data URLs (`image/svg+xml`, …) stay untouched.
pub fn materialize_inline_images(scratch_dir: Option<&Path>, prefix: &str, body: &str) -> Materialized {
    if !body.contains("](data:image/") {
        return Materialized { body: body.to_string(), files: Vec::new() };
    }
    let mut out = String::with_capacity(body.len());
    let mut files = Vec::new();
    let mut rest = body;
    let mut index = 0usize;
    while let Some(start) = rest.find("![") {
        out.push_str(&rest[..start]);
        let candidate = &rest[start..];
        if let Some(img) = parse_inline_image(candidate) {
            let extracted = extract_image(scratch_dir, prefix, index, &img);
            out.push_str(&extracted.note);
            if let Some(path) = extracted.path {
                files.push(path);
            }
            rest = &candidate[img.consumed..];
            index += 1;
        } else {
            out.push_str("![");
            rest = &candidate[2..];
        }
    }
    out.push_str(rest);
    Materialized { body: out, files }
}

/// Strip inline image data URLs without touching the filesystem (forwarded reports).
pub fn strip_inline_images(body: &str) -> String {
    materialize_inline_images(None, "report", body).body
}

struct ParsedImage<'a> {
    consumed: usize,
    alt: &'a str,
    mime: &'a str,
    b64: &'a str,
}

fn parse_inline_image(md: &str) -> Option<ParsedImage<'_>> {
    let after_open = md.strip_prefix("![")?;
    let alt_end_rel = after_open.find("](")?;
    let alt = &after_open[..alt_end_rel];
    if alt.len() > 200 || alt.contains('\n') {
        return None;
    }
    let url_start = 2 + alt_end_rel + 2;
    let rest = md.get(url_start..)?;
    let mime_rest = rest.strip_prefix("data:image/")?;
    let semi = mime_rest.find(";base64,")?;
    if semi == 0 || semi > 16 {
        return None;
    }
    let mime = &mime_rest[..semi];
    if extension_for_mime(mime).is_none() {
        return None;
    }
    let b64_start = url_start + "data:image/".len() + semi + ";base64,".len();
    let b64_rest = &md[b64_start..];
    let paren = b64_rest.find(')')?;
    let b64 = &b64_rest[..paren];
    if b64.contains('\n') {
        return None;
    }
    Some(ParsedImage { consumed: b64_start + paren + 1, alt, mime, b64 })
}

struct Extracted {
    note: String,
    path: Option<PathBuf>,
}

fn extract_image(scratch_dir: Option<&Path>, prefix: &str, index: usize, img: &ParsedImage) -> Extracted {
    let alt = clean_alt(img.alt);
    let n = index + 1;
    if img.b64.is_empty() || img.b64.len() > MAX_IMAGE_DATA_URL {
        let kb = (img.b64.len() * 3 / 4).div_ceil(1024);
        return Extracted {
            note: format!("[image #{}: {} · ~{} KB · inline image omitted (size outside limit)]", n, alt, kb),
            path: None,
        };
    }
    let bytes = match decode_base64_std(img.b64) {
        Some(bytes) if !bytes.is_empty() && bytes.len() <= MAX_IMAGE_BYTES => bytes,
        _ => {
            return Extracted {
                note: format!("[image #{}: {} · unreadable inline image omitted]", n, alt),
                path: None,
            };
        }
    };
    let kb = bytes.len().div_ceil(1024);
    if index >= MAX_EXTRACTED_IMAGES {
        return Extracted {
            note: format!("[image #{}: {} · {} KB · extra inline image omitted]", n, alt, kb),
            path: None,
        };
    }
    let ext = extension_for_mime(img.mime).unwrap_or("bin");
    if let Some(dir) = scratch_dir {
        let path = dir.join(format!("{}-{}.{}", sanitize_prefix(prefix), index, ext));
        if fs::create_dir_all(dir).is_ok() && fs::write(&path, &bytes).is_ok() {
            return Extracted {
                note: format!(
                    "[image #{}: {} · {} KB · saved to {} — read this image file if you need to view it]",
                    n, alt, kb, path.display()
                ),
                path: Some(path),
            };
        }
    }
    Extracted {
        note: format!("[image #{}: {} · {} KB · attached in the Relay message]", n, alt, kb),
        path: None,
    }
}

/// `mime` is the subtype after `data:image/` (e.g. `png`, `jpeg`).
fn extension_for_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "png" => Some("png"),
        "jpeg" => Some("jpg"),
        "webp" => Some("webp"),
        "gif" => Some("gif"),
        _ => None,
    }
}

fn clean_alt(alt: &str) -> String {
    let cleaned: String = alt
        .chars()
        .map(|c| if c.is_control() || c == '[' || c == ']' { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "image".to_string()
    } else {
        collapsed.chars().take(80).collect()
    }
}

fn sanitize_prefix(prefix: &str) -> String {
    let clean: String = prefix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    if clean.is_empty() { "image".to_string() } else { clean }
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64_std(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let total = bytes.len();
    for (ci, chunk) in bytes.chunks_exact(4).enumerate() {
        let last = (ci + 1) * 4 == total;
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';
        if pad_c && !pad_d {
            return None;
        }
        if (pad_c || pad_d) && !last {
            return None;
        }
        let c = if pad_c { 0 } else { b64_val(chunk[2])? };
        let d = if pad_d { 0 } else { b64_val(chunk[3])? };
        out.push((a << 2) | (b >> 4));
        if !pad_c {
            out.push((b << 4) | (c >> 2));
        }
        if !pad_d {
            out.push((c << 6) | d);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("relay-inline-images-{}-{}-{}", tag, std::process::id(), nanos));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    #[test]
    fn base64_decoder_matches_standard_alphabet_and_padding() {
        assert_eq!(decode_base64_std("TWFu").unwrap(), b"Man");
        assert_eq!(decode_base64_std("TWE=").unwrap(), b"Ma");
        assert_eq!(decode_base64_std("TQ==").unwrap(), b"M");
        assert_eq!(decode_base64_std(PNG_1X1).unwrap().len(), 70);
        assert!(decode_base64_std("abc").is_none());
        assert!(decode_base64_std("TQ=A").is_none());
        assert!(decode_base64_std("****").is_none());
    }

    #[test]
    fn materialize_writes_png_and_replaces_data_url_with_readable_note() {
        let dir = temp_dir("ok");
        let body = format!("look at this screenshot\n\n![shot.png](data:image/png;base64,{})", PNG_1X1);
        let m = materialize_inline_images(Some(&dir), "msg-42-opendesign", &body);
        assert!(!m.body.contains("data:image/"));
        assert!(!m.body.contains(PNG_1X1), "base64 must not enter the prompt");
        assert!(m.body.starts_with("look at this screenshot\n\n[image #1: shot.png · 1 KB · saved to "));
        assert!(m.body.contains("read this image file if you need to view it]"), "{}", m.body);
        assert_eq!(m.files.len(), 1);
        let path = &m.files[0];
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), "msg-42-opendesign-0.png");
        let written = fs::read(path).unwrap();
        assert_eq!(written, decode_base64_std(PNG_1X1).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn materialize_strips_without_filesystem_when_scratch_dir_missing() {
        let body = format!("![a.png](data:image/jpeg;base64,{})", PNG_1X1);
        let m = materialize_inline_images(None, "msg-7-agent", &body);
        assert!(m.files.is_empty());
        assert!(m.body.contains("[image #1: a.png · 1 KB · attached in the Relay message]"), "{}", m.body);
        assert!(!m.body.contains("data:image"));
    }

    #[test]
    fn materialize_leaves_unsupported_or_malformed_markdown_untouched() {
        let svg = "![x.svg](data:image/svg+xml;base64,PHN2Zz4=)";
        assert_eq!(materialize_inline_images(None, "p", svg).body, svg);
        let https = "![shot](https://example.com/a.png)";
        assert_eq!(materialize_inline_images(None, "p", https).body, https);
        let plain = "no images here";
        assert_eq!(materialize_inline_images(None, "p", plain).body, plain);
    }

    #[test]
    fn materialize_handles_multiple_images_and_invalid_base64() {
        let body = format!(
            "first\n![one.png](data:image/png;base64,{})\n![bad.png](data:image/png;base64,***)\n![two.png](data:image/png;base64,{})",
            PNG_1X1, PNG_1X1
        );
        let m = materialize_inline_images(None, "msg-9-a", &body);
        assert!(m.body.contains("[image #1: one.png"));
        assert!(m.body.contains("[image #2: bad.png · unreadable inline image omitted]"), "{}", m.body);
        assert!(m.body.contains("[image #3: two.png"));
        assert!(!m.body.contains("data:image"));
    }

    #[test]
    fn strip_inline_images_removes_data_urls_for_forwarded_reports() {
        let body = format!("narrative\n\n![chart.png](data:image/png;base64,{})", PNG_1X1);
        let stripped = strip_inline_images(&body);
        assert!(stripped.starts_with("narrative\n\n[image #1: chart.png"));
        assert!(!stripped.contains(PNG_1X1));
    }
}
