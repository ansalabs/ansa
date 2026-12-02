//! Decrypted clipboard content.
//!
//! [`ClipboardContent`] is the primary type that owns accepted plaintext. It is
//! not `Clone`, its `Debug` implementation prints only shape information, and
//! it overwrites its buffers on drop. Rejected [`crate::filter::SnapshotContent`]
//! and adapter scratch buffers also wipe on a best-effort basis, but copies
//! made by the caller (for example by formatting a preview) are outside that
//! guarantee, so callers should keep previews bounded and turn the store lock
//! on when done.

use std::fmt;
use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageFormat, Limits};

use crate::model::ClipboardFormat;

/// Native representation of a stored image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageEncoding {
    /// PNG data, including images saved by older versions.
    Png,
    /// Windows `CF_DIB`.
    Dib,
    /// Windows `CF_DIBV5`.
    DibV5,
}

impl ImageEncoding {
    #[cfg(windows)]
    pub(crate) fn dimensions(self, bytes: &[u8]) -> Option<(u32, u32)> {
        match self {
            Self::Png => Some(png_decoder(bytes)?.dimensions()),
            Self::Dib | Self::DibV5 => Some(dib_decoder(bytes)?.dimensions()),
        }
    }

    pub(crate) fn decode(self, bytes: &[u8]) -> Option<DynamicImage> {
        match self {
            Self::Png => decode_image(png_decoder(bytes)?),
            Self::Dib | Self::DibV5 => decode_dib(bytes),
        }
    }
}

fn png_decoder(bytes: &[u8]) -> Option<image::codecs::png::PngDecoder<Cursor<&[u8]>>> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits).ok()
}

fn dib_decoder(bytes: &[u8]) -> Option<image::codecs::bmp::BmpDecoder<Cursor<&[u8]>>> {
    image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(bytes)).ok()
}

fn decode_dib(bytes: &[u8]) -> Option<DynamicImage> {
    let header_size = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    let version_with_inline_masks = matches!(header_size, 108 | 124);
    if !version_with_inline_masks || bytes.get(16..20)? != 3u32.to_le_bytes() {
        return decode_image(dib_decoder(bytes)?);
    }

    // The headerless decoder skips 12 extra mask bytes for V4/V5. These
    // packed Windows formats already put the masks inside their header.
    // Give the preview decoder a BMP file header with the actual pixel offset.
    let file_size = u32::try_from(bytes.len().checked_add(14)?).ok()?;
    let used_colors = u32::from_le_bytes(bytes.get(32..36)?.try_into().ok()?);
    let offset = (14 + header_size).checked_add(used_colors.checked_mul(4)?)?;
    if offset > file_size {
        return None;
    }
    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&offset.to_le_bytes());
    bmp.extend_from_slice(bytes);
    let image = image::codecs::bmp::BmpDecoder::new(Cursor::new(bmp.as_slice()))
        .ok()
        .and_then(decode_image);
    wipe_bytes(&mut bmp);
    image
}

fn decode_image(decoder: impl ImageDecoder) -> Option<DynamicImage> {
    if decoder.total_bytes() > 128 * 1024 * 1024 {
        return None;
    }
    DynamicImage::from_decoder(decoder).ok()
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(crate) fn normalize_native_image(
    bytes: &[u8],
    format: ImageFormat,
) -> Result<(Vec<u8>, u32, u32), crate::ClipboardError> {
    use image::{GenericImageView as _, ImageEncoder as _, ImageReader};
    use std::io::{self, Write};

    use crate::model::MAX_IMAGE_BYTES;

    struct BoundedPng(Vec<u8>);

    impl Write for BoundedPng {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > MAX_IMAGE_BYTES - self.0.len() {
                return Err(io::Error::other(
                    "encoded image exceeds the clipboard limit",
                ));
            }
            self.0.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for BoundedPng {
        fn drop(&mut self) {
            wipe_bytes(&mut self.0);
        }
    }

    let invalid = || crate::ClipboardError::MalformedPayload {
        reason: "clipboard image could not be decoded within the capture limits",
    };
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err(invalid());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    // ImageReader::decode reserves the decoded size before allocating pixels.
    let image = reader.decode().map_err(|_| invalid())?;
    let (width, height) = image.dimensions();
    if format == ImageFormat::Png {
        return Ok((bytes.to_vec(), width, height));
    }
    let mut output = BoundedPng(Vec::new());
    image::codecs::png::PngEncoder::new(&mut output)
        .write_image(image.as_bytes(), width, height, image.color().into())
        .map_err(|_| invalid())?;
    Ok((std::mem::take(&mut output.0), width, height))
}

/// Decrypted text, file-list or image content.
#[derive(PartialEq, Eq)]
pub enum ClipboardContent {
    /// Unicode text.
    Text(String),
    /// Absolute or relative paths from a file list.
    FileList(Vec<String>),
    /// A full-size clipboard image and its pixel dimensions.
    Image {
        /// Original clipboard bytes.
        bytes: Vec<u8>,
        /// Format of those bytes.
        encoding: ImageEncoding,
        /// Image width.
        width: u32,
        /// Image height.
        height: u32,
    },
}

impl ClipboardContent {
    /// Construct text content.
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    /// Construct file-list content.
    #[must_use]
    pub fn file_list(paths: Vec<String>) -> Self {
        Self::FileList(paths)
    }

    /// Construct PNG image content.
    #[must_use]
    pub fn image(png: Vec<u8>, width: u32, height: u32) -> Self {
        Self::Image {
            bytes: png,
            encoding: ImageEncoding::Png,
            width,
            height,
        }
    }

    /// Encode a display-only thumbnail. The stored bytes are left untouched.
    #[must_use]
    pub fn image_preview_png(&self) -> Option<(Vec<u8>, u32, u32)> {
        let image = self.image_preview_rgba()?;
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .ok()?;
        Some((png, image.width(), image.height()))
    }

    pub(crate) fn image_preview_rgba(&self) -> Option<image::RgbaImage> {
        let Self::Image {
            bytes, encoding, ..
        } = self
        else {
            return None;
        };
        let image = encoding.decode(bytes)?;
        let image = if image.width() > 1280 || image.height() > 1280 {
            image.thumbnail(1280, 1280)
        } else {
            image
        };
        Some(image.into_rgba8())
    }

    /// The corresponding format.
    #[must_use]
    pub fn format(&self) -> ClipboardFormat {
        match self {
            Self::Text(_) => ClipboardFormat::Text,
            Self::FileList(_) => ClipboardFormat::FileList,
            Self::Image { .. } => ClipboardFormat::Image,
        }
    }

    /// Payload size in bytes, excluding any envelope.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Text(value) => value.len(),
            Self::FileList(paths) => paths
                .iter()
                .fold(0usize, |total, path| total.saturating_add(path.len())),
            Self::Image { bytes, .. } => bytes.len(),
        }
    }

    /// Number of file paths, or `None` for text.
    #[must_use]
    pub fn file_count(&self) -> Option<usize> {
        match self {
            Self::Text(_) | Self::Image { .. } => None,
            Self::FileList(paths) => Some(paths.len()),
        }
    }

    /// A bounded preview for display or search results.
    ///
    /// At most `max_chars` Unicode scalar values are returned; a truncated
    /// result ends with `...`. This necessarily creates a plaintext copy for the
    /// caller.
    #[must_use]
    pub fn preview(&self, max_chars: usize) -> String {
        match self {
            Self::Text(value) => truncate(value, max_chars),
            Self::FileList(paths) => {
                let mut joined = String::new();
                for path in paths {
                    if !joined.is_empty() {
                        joined.push('\n');
                    }
                    joined.push_str(path);
                    if joined.chars().count() >= max_chars {
                        break;
                    }
                }
                truncate(&joined, max_chars)
            }
            Self::Image { width, height, .. } => format!("Image ({width}×{height})"),
        }
    }

    /// Overwrite the owned buffers.
    pub fn wipe(&mut self) {
        match self {
            Self::Text(value) => wipe_string(value),
            Self::FileList(paths) => {
                for path in paths {
                    wipe_string(path);
                }
            }
            Self::Image { bytes, .. } => wipe_bytes(bytes),
        }
    }
}

impl fmt::Debug for ClipboardContent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(value) => formatter
                .debug_struct("ClipboardContent::Text")
                .field("characters", &value.chars().count())
                .finish_non_exhaustive(),
            Self::FileList(paths) => formatter
                .debug_struct("ClipboardContent::FileList")
                .field("files", &paths.len())
                .finish_non_exhaustive(),
            Self::Image {
                bytes,
                width,
                height,
                ..
            } => formatter
                .debug_struct("ClipboardContent::Image")
                .field("bytes", &bytes.len())
                .field("width", width)
                .field("height", height)
                .finish_non_exhaustive(),
        }
    }
}

impl Drop for ClipboardContent {
    fn drop(&mut self) {
        self.wipe();
    }
}

fn truncate(value: &str, max_chars: usize) -> String {
    let mut output = String::new();
    for (index, character) in value.chars().enumerate() {
        if index >= max_chars {
            output.push_str("...");
            break;
        }
        output.push(character);
    }
    output
}

pub(crate) fn wipe_bytes(bytes: &mut [u8]) {
    // SAFETY: `bytes` is a valid, exclusively borrowed initialized buffer.
    // Volatile writes prevent the compiler from eliding the overwrite.
    unsafe {
        for byte in bytes {
            std::ptr::write_volatile(byte, 0);
        }
    }
}

#[cfg(windows)]
pub(crate) fn wipe_utf16(units: &mut [u16]) {
    // SAFETY: `units` is a valid, exclusively borrowed initialized buffer.
    // Volatile writes prevent the compiler from eliding the overwrite.
    unsafe {
        for unit in units {
            std::ptr::write_volatile(unit, 0);
        }
    }
}

pub(crate) fn wipe_string(value: &mut str) {
    // SAFETY: the string slice is initialized, exclusively borrowed and `len`
    // bytes long. Writing zero bytes keeps every byte valid UTF-8 (NUL is a
    // valid scalar value) and does not change the length. Volatile writes
    // prevent the compiler from eliding the overwrite.
    unsafe {
        for byte in value.as_bytes_mut() {
            std::ptr::write_volatile(byte, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_preview_do_not_echo_unbounded_content() {
        let content = ClipboardContent::text("correct horse battery staple");
        assert!(!format!("{content:?}").contains("horse"));
        assert_eq!(content.preview(7), "correct...");
        assert_eq!(content.preview(100), "correct horse battery staple");
    }

    #[test]
    fn file_list_preview_is_bounded() {
        let content =
            ClipboardContent::file_list(vec!["C:\\one.txt".to_owned(), "C:\\two.txt".to_owned()]);
        assert_eq!(content.file_count(), Some(2));
        assert!(content.preview(10).chars().count() <= 13);
        assert_eq!(content.preview(200), "C:\\one.txt\nC:\\two.txt".to_owned());
    }

    #[test]
    fn wiping_overwrites_the_buffer() {
        let mut content = ClipboardContent::text("sentinel-secret-value");
        content.wipe();
        match &content {
            ClipboardContent::Text(value) => {
                assert!(value.bytes().all(|byte| byte == 0));
            }
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong variant")
            }
        }
    }
}
