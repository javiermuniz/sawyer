//! Image MIME detection by magic bytes.
//!
//! Recognizes still formats supported by the `read` tool: JPEG, PNG, GIF, and
//! WebP. Animated PNGs and JPEG-XR (`0xf7`) return `None`.

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// Detect a supported image MIME type from the leading bytes of a file, or
/// `None` if the bytes are not a supported (still) image.
pub fn detect_supported_image_mime_type(buffer: &[u8]) -> Option<&'static str> {
    if starts_with(buffer, &[0xff, 0xd8, 0xff]) {
        // 0xf7 marks JPEG-XR, which the model APIs do not accept.
        return if buffer.get(3) == Some(&0xf7) {
            None
        } else {
            Some("image/jpeg")
        };
    }
    if starts_with(buffer, &PNG_SIGNATURE) {
        return if is_png(buffer) && !is_animated_png(buffer) {
            Some("image/png")
        } else {
            None
        };
    }
    if starts_with_ascii(buffer, 0, "GIF") {
        return Some("image/gif");
    }
    if starts_with_ascii(buffer, 0, "RIFF") && starts_with_ascii(buffer, 8, "WEBP") {
        return Some("image/webp");
    }
    None
}

fn is_png(buffer: &[u8]) -> bool {
    buffer.len() >= 16
        && read_u32_be(buffer, PNG_SIGNATURE.len()) == 13
        && starts_with_ascii(buffer, 12, "IHDR")
}

fn is_animated_png(buffer: &[u8]) -> bool {
    let mut offset = PNG_SIGNATURE.len();
    while offset + 8 <= buffer.len() {
        let chunk_length = read_u32_be(buffer, offset) as usize;
        let chunk_type_offset = offset + 4;
        match &buffer[chunk_type_offset..chunk_type_offset + 4] {
            b"acTL" => return true,
            b"IDAT" => return false,
            kind if !kind.iter().all(u8::is_ascii_alphabetic) => return false,
            _ => (),
        }
        let next_offset = offset + 8 + chunk_length + 4;
        if next_offset <= offset || next_offset > buffer.len() {
            return false;
        }
        offset = next_offset;
    }
    false
}

fn read_u32_be(buffer: &[u8], offset: usize) -> u32 {
    let b = |i: usize| buffer.get(offset + i).copied().unwrap_or(0) as u32;
    (b(0) << 24) | (b(1) << 16) | (b(2) << 8) | b(3)
}

fn starts_with(buffer: &[u8], bytes: &[u8]) -> bool {
    buffer.len() >= bytes.len() && &buffer[..bytes.len()] == bytes
}

fn starts_with_ascii(buffer: &[u8], offset: usize, text: &str) -> bool {
    let bytes = text.as_bytes();
    buffer.len() >= offset + bytes.len() && &buffer[offset..offset + bytes.len()] == bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_png() {
        let mut buf = PNG_SIGNATURE.to_vec();
        buf.extend_from_slice(&[0, 0, 0, 13]); // IHDR length
        buf.extend_from_slice(b"IHDR");
        buf.extend_from_slice(&[0u8; 16]);
        assert_eq!(detect_supported_image_mime_type(&buf), Some("image/png"));
    }

    #[test]
    fn detects_jpeg_and_gif() {
        assert_eq!(
            detect_supported_image_mime_type(&[0xff, 0xd8, 0xff, 0xe0]),
            Some("image/jpeg")
        );
        assert_eq!(
            detect_supported_image_mime_type(b"GIF89a...."),
            Some("image/gif")
        );
    }

    #[test]
    fn rejects_text() {
        assert_eq!(detect_supported_image_mime_type(b"hello world"), None);
    }
}
