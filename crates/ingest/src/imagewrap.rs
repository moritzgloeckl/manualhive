//! Wraps an uploaded image (JPEG, PNG, WebP, TIFF) into a one-page PDF so the
//! rest of the pipeline and the viewer only deal with PDFs. The original file
//! stays untouched in the store; the PDF is a derived file.
//!
//! Plain JPEGs are embedded byte-for-byte (no re-encoding). Other images, and
//! JPEGs that need an EXIF rotation or are CMYK, are decoded and embedded as
//! lossless Flate-compressed samples. Decoding is bounded by [`limits`].

use std::io::Cursor;

use image::{ColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use crate::IngestError;
use crate::pdfwrite::{ColorSpace, Document, Image, ImageFilter, Item, Page};

/// Largest image accepted (pixels).
pub const MAX_IMAGE_PIXELS: u64 = 60_000_000;
/// Longer side of the generated page in points (A4 height).
pub const PAGE_LONG_SIDE_PT: f32 = 842.0;

/// Decoder limits for untrusted images.
pub fn limits() -> Limits {
    let mut l = Limits::default();
    l.max_image_width = Some(30_000);
    l.max_image_height = Some(30_000);
    l.max_alloc = Some(512 * 1024 * 1024);
    l
}

fn img_err(e: image::ImageError) -> IngestError {
    IngestError::Image(e.to_string())
}

/// Builds the one-page PDF for an image file's bytes.
pub fn image_to_pdf(bytes: &[u8]) -> Result<Vec<u8>, IngestError> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(IngestError::Io)?;
    reader.limits(limits());
    let format = reader
        .format()
        .ok_or_else(|| IngestError::Image("unknown image format".into()))?;
    let mut decoder = reader.into_decoder().map_err(img_err)?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return Err(IngestError::Image("the image is empty".into()));
    }
    if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
        return Err(IngestError::Image(format!(
            "the image is too large ({w}x{h} pixels; at most {} megapixels)",
            MAX_IMAGE_PIXELS / 1_000_000
        )));
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let color = decoder.color_type();

    let image = if format == ImageFormat::Jpeg
        && orientation == image::metadata::Orientation::NoTransforms
        && matches!(color, ColorType::L8 | ColorType::Rgb8)
    {
        Image {
            width: w,
            height: h,
            color: if color == ColorType::L8 {
                ColorSpace::Gray
            } else {
                ColorSpace::Rgb
            },
            filter: ImageFilter::Dct,
            data: bytes.to_vec(),
        }
    } else {
        let mut img = DynamicImage::from_decoder(decoder).map_err(img_err)?;
        img.apply_orientation(orientation);
        raw_image(&img)
    };

    let (pw, ph) = page_size(image.width, image.height);
    let page = Page {
        width: pw,
        height: ph,
        rotate: 0,
        crop: None,
        items: vec![Item::Image {
            x: 0.0,
            y: 0.0,
            w: pw,
            h: ph,
            image,
        }],
    };
    Ok(Document {
        pages: vec![page],
        ..Default::default()
    }
    .to_bytes())
}

/// Page size in points for an image: the longer side is
/// [`PAGE_LONG_SIDE_PT`], the aspect ratio is kept.
pub fn page_size(w: u32, h: u32) -> (f32, f32) {
    let scale = PAGE_LONG_SIDE_PT / w.max(h) as f32;
    ((w as f32 * scale).max(1.0), (h as f32 * scale).max(1.0))
}

/// Raw 8-bit samples of a decoded image: grayscale stays gray, anything
/// with alpha is composited onto white.
pub fn raw_image(img: &DynamicImage) -> Image {
    let gray = matches!(
        img.color(),
        ColorType::L8 | ColorType::L16 | ColorType::La8 | ColorType::La16
    );
    let has_alpha = img.color().has_alpha();
    if gray {
        let la = img.to_luma_alpha8();
        let data = la
            .pixels()
            .map(|p| {
                if has_alpha {
                    blend(p.0[0], p.0[1])
                } else {
                    p.0[0]
                }
            })
            .collect();
        Image {
            width: la.width(),
            height: la.height(),
            color: ColorSpace::Gray,
            filter: ImageFilter::Flate,
            data,
        }
    } else {
        let rgba = img.to_rgba8();
        let mut data = Vec::with_capacity(rgba.as_raw().len() / 4 * 3);
        for p in rgba.pixels() {
            let [r, g, b, a] = p.0;
            if has_alpha {
                data.extend_from_slice(&[blend(r, a), blend(g, a), blend(b, a)]);
            } else {
                data.extend_from_slice(&[r, g, b]);
            }
        }
        Image {
            width: rgba.width(),
            height: rgba.height(),
            color: ColorSpace::Rgb,
            filter: ImageFilter::Flate,
            data,
        }
    }
}

/// Composites a sample with alpha over white.
fn blend(v: u8, a: u8) -> u8 {
    let (v, a) = (u32::from(v), u32::from(a));
    ((v * a + 255 * (255 - a) + 127) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(img: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn jpeg_is_embedded_unchanged_and_png_losslessly() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(40, 20, |x, y| {
            image::Rgb([(x * 6) as u8, (y * 12) as u8, 128])
        }));
        let jpeg = encode(&img, ImageFormat::Jpeg);
        let pdf = image_to_pdf(&jpeg).unwrap();
        assert!(pdf.windows(jpeg.len()).any(|w| w == jpeg.as_slice()));
        assert!(pdf.windows(10).any(|w| w == b"/DCTDecode"));
        assert!(pdf.windows(19).any(|w| w == b"/MediaBox [0 0 842 "));

        let png = encode(&img, ImageFormat::Png);
        let pdf = image_to_pdf(&png).unwrap();
        assert!(pdf.windows(12).any(|w| w == b"/FlateDecode"));
        assert!(pdf.windows(10).any(|w| w == b"/DeviceRGB"));
    }

    #[test]
    fn alpha_and_gray_and_garbage() {
        assert_eq!(blend(0, 255), 0);
        assert_eq!(blend(0, 0), 255);
        let img = DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_pixel(
            2,
            2,
            image::LumaA([0, 0]),
        ));
        let raw = raw_image(&img);
        assert_eq!(raw.color, ColorSpace::Gray);
        assert_eq!(raw.data, vec![255; 4]);
        assert!(matches!(
            image_to_pdf(b"definitely not an image"),
            Err(IngestError::Image(_))
        ));
        assert_eq!(page_size(1000, 500), (842.0, 421.0));
        assert_eq!(page_size(500, 1000), (421.0, 842.0));
    }
}
