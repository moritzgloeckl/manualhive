//! Nameplate photos: cleaning an uploaded photo for storage and
//! reading it with tesseract.
//!
//! [`normalize_photo`] decodes a JPEG, PNG or WebP photo (bounded size),
//! turns it upright by its EXIF orientation, scales it to at most
//! [`STORED_MAX_SIDE`] pixels and re-encodes it as a JPEG. The re-encoded
//! file carries no metadata at all: GPS position, camera, time and the
//! orientation tag (already applied) are gone.
//!
//! [`read`] runs tesseract in sparse-text mode on the photo in up to four
//! rotations (0°, 90°, 270°, 180°: plates are often photographed sideways)
//! and keeps the reading whose parsed fields
//! ([`manualhive_core::nameplate::parse`]) score best; it stops early once
//! brand, a labelled model and a serial were found. It runs on the ingest
//! worker threads (see the pipeline), never on a request thread.

use std::io::Cursor;
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader};
use manualhive_core::nameplate::{self, Nameplate};
use manualhive_core::store::{FileKind, sniff};

use crate::IngestError;
use crate::ocr::{PSM_SPARSE, Tesseract};

/// Longest side of a stored nameplate photo (pixels): enough for small
/// print on a 12 MP phone photo of a plate.
pub const STORED_MAX_SIDE: u32 = 3000;
/// JPEG quality of the stored photo.
pub const STORED_QUALITY: u8 = 88;
/// Largest decoded image accepted (pixels per side), against
/// decompression bombs: a 9000 × 9000 RGB image is 243 MB decoded.
pub const MAX_DECODED_SIDE: u32 = 9_000;
/// Most memory one decode may allocate (bytes): together with
/// [`MAX_DECODED_SIDE`] and the single-permit photo pool of the server,
/// a hostile photo (a small PNG declaring a huge canvas) cannot push a
/// 2 GB Raspberry Pi into swap.
pub const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;
/// Longest side of the image handed to tesseract.
const OCR_MAX_SIDE: u32 = 2400;
/// Images whose longest side is smaller are scaled up for tesseract.
const OCR_MIN_SIDE: u32 = 1200;
/// Resolution reported to tesseract (it sizes its expectations by it).
const OCR_DPI: f32 = 300.0;
/// Rotations tried, in order (degrees clockwise).
pub const ROTATIONS: [u16; 4] = [0, 90, 270, 180];

/// A photo ready for the store.
#[derive(Debug, Clone)]
pub struct NormalizedPhoto {
    /// JPEG without metadata.
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Decodes a photo with the size limits, scales it down to `max_side` with
/// the cheap box filter of [`DynamicImage::thumbnail`] (no float copy of
/// the full image) and only then applies the EXIF orientation, so a
/// rotation never copies the full-size image.
fn decode(bytes: &[u8], max_side: Option<u32>) -> Result<DynamicImage, IngestError> {
    let format = match sniff(bytes) {
        Some(FileKind::Jpeg) => ImageFormat::Jpeg,
        Some(FileKind::Png) => ImageFormat::Png,
        Some(FileKind::Webp) => ImageFormat::WebP,
        _ => {
            return Err(IngestError::Image(
                "a nameplate photo must be a JPEG, PNG or WebP image".into(),
            ));
        }
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODED_SIDE);
    limits.max_image_height = Some(MAX_DECODED_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits.clone());
    let bad = |e: image::ImageError| IngestError::Image(format!("cannot read this image: {e}"));
    let mut decoder = reader.into_decoder().map_err(bad)?;
    // `into_decoder` hands the limits to the decoder, but the pixel buffer
    // `from_decoder` allocates is only checked by `ImageReader::decode`:
    // reserve it here, before anything is allocated. The WebP decoder
    // builds the whole picture in a buffer of its own first (lossless: one
    // 32-bit ARGB word per pixel, whatever the output format) and converts
    // it into ours, so it peaks at our buffer plus 4 bytes per pixel.
    let extra = if format == ImageFormat::WebP {
        let (w, h) = decoder.dimensions();
        u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4)
    } else {
        0
    };
    limits
        .reserve(decoder.total_bytes().saturating_add(extra))
        .map_err(bad)?;
    let orientation = decoder.orientation().map_err(bad)?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(bad)?;
    if let Some(max) = max_side
        && img.width().max(img.height()) > max
    {
        img = img.thumbnail(max, max);
    }
    img.apply_orientation(orientation);
    Ok(img)
}

/// Whether a stored photo may be decoded for a guest: the file
/// is at most `max_bytes` long and a JPEG, PNG or WebP image whose header
/// declares no side longer than `max_side`. Only the file size and the
/// image header are read, never the pixels, so an oversized file (say,
/// from a restored backup of another installation) costs no memory.
pub fn stored_photo_fits(path: &std::path::Path, max_side: u32, max_bytes: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > max_bytes {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 16];
    let mut reader = std::io::BufReader::new(file);
    if std::io::Read::read_exact(&mut reader, &mut head).is_err() {
        return false;
    }
    let format = match sniff(&head) {
        Some(FileKind::Jpeg) => ImageFormat::Jpeg,
        Some(FileKind::Png) => ImageFormat::Png,
        Some(FileKind::Webp) => ImageFormat::WebP,
        _ => return false,
    };
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let reader = ImageReader::with_format(std::io::BufReader::new(file), format);
    match reader.into_dimensions() {
        Ok((w, h)) => w > 0 && h > 0 && w <= max_side && h <= max_side,
        Err(_) => false,
    }
}

/// Decodes an uploaded photo, applies its EXIF orientation, scales it down
/// to [`STORED_MAX_SIDE`] and re-encodes it as a JPEG without metadata.
pub fn normalize_photo(bytes: &[u8]) -> Result<NormalizedPhoto, IngestError> {
    reencode_photo(bytes, STORED_MAX_SIDE, STORED_QUALITY)
}

/// Decodes a photo (same limits as [`normalize_photo`]), applies its EXIF
/// orientation, scales it down to `max_side` and re-encodes it as a JPEG
/// of `quality` without any metadata (no GPS position, camera or time).
/// The technician pass serves stored nameplate photos through this,
/// so even a file that came in another way (a restored backup) leaves
/// without metadata.
pub fn reencode_photo(
    bytes: &[u8],
    max_side: u32,
    quality: u8,
) -> Result<NormalizedPhoto, IngestError> {
    let img = decode(bytes, Some(max_side))?;
    let rgb = match img {
        DynamicImage::ImageRgb8(rgb) => rgb,
        other => other.to_rgb8(),
    };
    let mut out = Vec::new();
    rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality))
        .map_err(|e| IngestError::Image(format!("cannot encode the photo: {e}")))?;
    Ok(NormalizedPhoto {
        jpeg: out,
        width: rgb.width(),
        height: rgb.height(),
    })
}

/// The best reading of a nameplate photo.
#[derive(Debug, Clone, Default)]
pub struct Reading {
    pub text: String,
    /// Degrees clockwise the photo was turned for this reading.
    pub rotation: u16,
    pub fields: Nameplate,
}

fn alnum(s: &str) -> usize {
    s.chars().filter(|c| c.is_alphanumeric()).count()
}

/// Grayscale at a size tesseract reads well.
fn ocr_image(img: &DynamicImage) -> GrayImage {
    let side = img.width().max(img.height()).max(1);
    let target = side.clamp(OCR_MIN_SIDE, OCR_MAX_SIDE);
    let gray = img.to_luma8();
    if target == side {
        return gray;
    }
    let scale = f64::from(target) / f64::from(side);
    let w = ((f64::from(gray.width()) * scale).round() as u32).max(1);
    let h = ((f64::from(gray.height()) * scale).round() as u32).max(1);
    image::imageops::resize(&gray, w, h, image::imageops::FilterType::CatmullRom)
}

/// 3×3 median filter: removes specks and grain, keeps letter strokes
/// (they are several pixels wide at the OCR size).
fn median3(img: &GrayImage) -> GrayImage {
    let (w, h) = img.dimensions();
    if w < 3 || h < 3 {
        return img.clone();
    }
    let src = img.as_raw();
    let mut out = img.clone();
    let dst: &mut [u8] = &mut out;
    let (wu, hu) = (w as usize, h as usize);
    let mut win = [0u8; 9];
    for y in 1..hu - 1 {
        for x in 1..wu - 1 {
            let mut k = 0;
            for dy in 0..3 {
                let row = (y + dy - 1) * wu;
                for dx in 0..3 {
                    win[k] = src[row + x + dx - 1];
                    k += 1;
                }
            }
            win.sort_unstable();
            dst[y * wu + x] = win[4];
        }
    }
    out
}

fn rotate(img: &GrayImage, degrees: u16) -> GrayImage {
    match degrees {
        90 => image::imageops::rotate90(img),
        180 => image::imageops::rotate180(img),
        270 => image::imageops::rotate270(img),
        _ => img.clone(),
    }
}

/// Reads a (stored) nameplate photo: tesseract in sparse-text mode in up to
/// four rotations; `extra_brands` are the household's brands. Each run is
/// killed after `timeout` or when `cancelled` returns `true`.
pub fn read(
    tess: &Tesseract,
    photo: &[u8],
    langs: &str,
    extra_brands: &[&str],
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<Reading, IngestError> {
    read_rotations(
        tess,
        photo,
        langs,
        extra_brands,
        timeout,
        cancelled,
        &ROTATIONS,
        &Nameplate::is_complete,
    )
}

/// Rotations tried for a manual cover (printed upright or sideways, rarely
/// upside down).
pub const COVER_ROTATIONS: [u16; 3] = [0, 90, 270];

/// Reads the cover of a paper manual (smart drawer purge): the same
/// OCR and rules as a nameplate, stopping as soon as brand and model were
/// found (covers carry no serial).
pub fn read_cover(
    tess: &Tesseract,
    photo: &[u8],
    langs: &str,
    extra_brands: &[&str],
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<Reading, IngestError> {
    read_rotations(
        tess,
        photo,
        langs,
        extra_brands,
        timeout,
        cancelled,
        &COVER_ROTATIONS,
        &|n: &Nameplate| n.brand.is_some() && n.model.is_some(),
    )
}

#[allow(clippy::too_many_arguments)]
fn read_rotations(
    tess: &Tesseract,
    photo: &[u8],
    langs: &str,
    extra_brands: &[&str],
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    rotations: &[u16],
    done: &dyn Fn(&Nameplate) -> bool,
) -> Result<Reading, IngestError> {
    let gray = median3(&ocr_image(&decode(photo, Some(OCR_MAX_SIDE))?));
    let mut best: Option<(u32, usize, Reading)> = None;
    for &degrees in rotations {
        let img = rotate(&gray, degrees);
        let page = tess.recognize_psm(&img, OCR_DPI, langs, PSM_SPARSE, timeout, cancelled)?;
        drop(img);
        let fields = nameplate::parse(&page.text, extra_brands);
        let (score, chars) = (fields.score(), alnum(&page.text));
        let complete = done(&fields);
        tracing::debug!(rotation = degrees, score, chars, "nameplate OCR attempt");
        if best
            .as_ref()
            .is_none_or(|(s, c, _)| (score, chars) > (*s, *c))
        {
            best = Some((
                score,
                chars,
                Reading {
                    text: page.text,
                    rotation: degrees,
                    fields,
                },
            ));
        }
        if complete {
            break;
        }
    }
    Ok(best.map(|(_, _, r)| r).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG with an EXIF APP1 segment (orientation 6 = rotate 90° CW, and
    /// a GPS IFD pointer) inserted after SOI.
    fn jpeg_with_exif(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, _| {
            if x < w / 2 {
                image::Rgb([250, 250, 250])
            } else {
                image::Rgb([10, 10, 10])
            }
        });
        let mut plain = Vec::new();
        img.write_with_encoder(JpegEncoder::new_with_quality(&mut plain, 90))
            .unwrap();
        // TIFF (big endian): IFD0 with Orientation=6 and GPSInfo -> IFD
        // with GPSLatitudeRef = 'N'.
        let mut tiff = b"MM\x00\x2a\x00\x00\x00\x08".to_vec();
        tiff.extend_from_slice(&[0, 2]); // two entries
        tiff.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0]);
        tiff.extend_from_slice(&[0x88, 0x25, 0, 4, 0, 0, 0, 1, 0, 0, 0, 38]);
        tiff.extend_from_slice(&[0, 0, 0, 0]); // no next IFD
        tiff.extend_from_slice(&[0, 1]); // GPS IFD at 38: one entry
        tiff.extend_from_slice(&[0x00, 0x01, 0, 2, 0, 0, 0, 2, b'N', 0, 0, 0]);
        tiff.extend_from_slice(&[0, 0, 0, 0]);
        let mut app1 = b"Exif\x00\x00".to_vec();
        app1.extend_from_slice(&tiff);
        let len = u16::try_from(app1.len() + 2).unwrap();
        let mut out = plain[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&plain[2..]);
        out
    }

    #[test]
    fn photos_are_turned_upright_and_lose_their_metadata() {
        let raw = jpeg_with_exif(40, 20);
        assert!(raw.windows(4).any(|w| w == b"Exif"));
        let p = normalize_photo(&raw).unwrap();
        // Orientation 6: the 40×20 image becomes 20×40.
        assert_eq!((p.width, p.height), (20, 40));
        assert!(!p.jpeg.windows(4).any(|w| w == b"Exif"), "EXIF kept");
        let back = image::load_from_memory(&p.jpeg).unwrap().to_luma8();
        // Turned clockwise: the light left half is now at the top.
        assert!(back.get_pixel(10, 5).0[0] > 200);
        assert!(back.get_pixel(10, 35).0[0] < 60);
    }

    #[test]
    fn big_photos_are_scaled_and_bad_input_refused() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::new(STORED_MAX_SIDE + 600, 100));
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let p = normalize_photo(&png).unwrap();
        assert_eq!(p.width, STORED_MAX_SIDE);
        assert!(normalize_photo(b"%PDF-1.7 not a photo").is_err());
        assert!(normalize_photo(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]).is_err());
    }

    /// A small PNG declaring a huge canvas is refused before its
    /// pixels are allocated; the largest accepted size still works.
    #[test]
    fn decompression_bombs_are_refused() {
        let encode = |w: u32, h: u32| {
            let img = DynamicImage::ImageLuma8(GrayImage::new(w, h));
            let mut png = Vec::new();
            img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                .unwrap();
            png
        };
        let bomb = encode(MAX_DECODED_SIDE + 3000, 4);
        assert!(bomb.len() < 1_000_000);
        let err = normalize_photo(&bomb).unwrap_err().to_string();
        assert!(err.contains("cannot read"), "{err}");
        let tall = encode(4, MAX_DECODED_SIDE + 1);
        assert!(normalize_photo(&tall).is_err());
        let ok = normalize_photo(&encode(MAX_DECODED_SIDE, 8)).unwrap();
        assert_eq!(ok.width, STORED_MAX_SIDE);
        // An RGBA canvas over the allocation limit is refused although
        // each side is allowed (8200² × 4 bytes ≈ 269 MB > 256 MiB): the
        // header is all the decoder reads before refusing.
        let err = normalize_photo(&png_header_only(8200, 8200))
            .unwrap_err()
            .to_string();
        assert!(err.contains("limit"), "{err}");
        let err = normalize_photo(&png_header_only(8000, 8000))
            .unwrap_err()
            .to_string();
        assert!(!err.contains("limit"), "{err}");

        // WebP peaks at its output plus a 4-byte ARGB word per pixel: a
        // lossless RGB canvas of 6680² (134 MB out + 178 MB ARGB = 312 MB)
        // is refused (twice the output, 268 MB, would have slipped under
        // 256 MiB), 6000² (108 + 144 = 252 MB) passes the budget and fails
        // on the missing pixels.
        for side in [7000, 6680] {
            let err = normalize_photo(&webp_header_only(side, side))
                .unwrap_err()
                .to_string();
            assert!(err.contains("limit"), "{side}: {err}");
        }
        let err = normalize_photo(&webp_header_only(6000, 6000))
            .unwrap_err()
            .to_string();
        assert!(!err.contains("limit"), "{err}");
        // A real (small) lossless WebP still works.
        let mut webp = Vec::new();
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            64,
            48,
            image::Rgb([200, 30, 30]),
        ))
        .write_to(&mut Cursor::new(&mut webp), ImageFormat::WebP)
        .unwrap();
        let ok = normalize_photo(&webp).unwrap();
        assert_eq!((ok.width, ok.height), (64, 48));
    }

    /// A lossless WebP (VP8L) whose header declares a `w`×`h` RGB canvas;
    /// the image data is missing.
    fn webp_header_only(w: u32, h: u32) -> Vec<u8> {
        // Signature 0x2f, then 14 bits width-1, 14 bits height-1, 1 bit
        // alpha (0), 3 bits version (0), little-endian bit order.
        let bits: u32 = (w - 1) | ((h - 1) << 14);
        let mut vp8l = vec![0x2f];
        vp8l.extend_from_slice(&bits.to_le_bytes());
        vp8l.extend_from_slice(&[0; 8]);
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((4 + 8 + vp8l.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBPVP8L");
        out.extend_from_slice(&(vp8l.len() as u32).to_le_bytes());
        out.extend_from_slice(&vp8l);
        out
    }

    /// A PNG signature, an IHDR chunk (RGBA, 8 bit), an empty IDAT and IEND:
    /// the canvas is declared, the pixels are missing.
    fn png_header_only(w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut chunk = |kind: &[u8], data: &[u8]| {
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc32(&body).to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", &[]);
        chunk(b"IEND", &[]);
        out
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for b in data {
            crc ^= u32::from(*b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn ocr_image_size() {
        let small = DynamicImage::ImageLuma8(GrayImage::new(600, 300));
        assert_eq!(ocr_image(&small).width(), OCR_MIN_SIDE);
        let big = DynamicImage::ImageLuma8(GrayImage::new(3000, 1000));
        assert_eq!(ocr_image(&big).width(), OCR_MAX_SIDE);
        let g = GrayImage::new(3, 2);
        assert_eq!(rotate(&g, 90).dimensions(), (2, 3));
        assert_eq!(rotate(&g, 180).dimensions(), (3, 2));
    }
}
