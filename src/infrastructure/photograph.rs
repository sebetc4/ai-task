use std::io::Cursor;

use anyhow::{Context, Result, anyhow, bail};
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader,
};
use moxcms::{ColorProfile, Layout, TransformOptions};

use crate::domain::image::Size;

/// In bytes.
pub const FILE_LIMIT: u64 = 32 << 20;

const PIXEL_LIMIT: u64 = 64_000_000;

#[derive(Debug)]
pub struct Photograph {
    pub png: Vec<u8>,
    pub size: Size,
}

/// Upright, in sRGB and at the size it is sent at: sd-server reads neither the orientation nor the
/// colour profile of a file, and edits from the instruction alone when it cannot read the file.
pub fn prepared(bytes: &[u8]) -> Result<Photograph> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    match reader.format() {
        Some(ImageFormat::Jpeg) if !jpeg_ends(bytes) => {
            bail!("it is a JPEG cut before its end, which would be edited with its lost part grey")
        }
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP) => {}
        _ => bail!("it is no JPEG, PNG or WebP"),
    }
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > PIXEL_LIMIT {
        bail!("it holds {width}x{height} pixels, more than the 64 million pixels ai-task reads");
    }
    let profile = decoder.icc_profile()?;
    // A WebP's may keep the header it had in a JPEG, which `ImageDecoder::orientation` does not read.
    let exif = decoder.exif_metadata()?.unwrap_or_default();
    let orientation = exif.strip_prefix(b"Exif\0\0").unwrap_or(&exif);
    let orientation =
        Orientation::from_exif_chunk(orientation).unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let size = Size::of_photograph(image.width(), image.height())
        .map_err(|cause| anyhow!("at the size it would be sent at, {cause}"))?;
    let image = image.resize_exact(size.width, size.height, FilterType::Lanczos3);
    let (pixels, layout, colours) = match image.color().has_alpha() {
        true => (
            image.into_rgba8().into_raw(),
            Layout::Rgba,
            ExtendedColorType::Rgba8,
        ),
        false => (
            image.into_rgb8().into_raw(),
            Layout::Rgb,
            ExtendedColorType::Rgb8,
        ),
    };
    let pixels = match profile {
        Some(profile) => in_srgb(&pixels, &profile, layout)
            .context("its colour profile cannot be converted: save it in sRGB first")?,
        None => pixels,
    };
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(&pixels, size.width, size.height, colours)?;
    Ok(Photograph { png, size })
}

/// A decoder fills what a cut JPEG lacks with grey. The end is looked for after the first scan
/// begins: a camera's thumbnail, in a segment before it, has an end of its own.
fn jpeg_ends(bytes: &[u8]) -> bool {
    let mut rest = bytes.get(2..).unwrap_or_default();
    loop {
        rest = match rest {
            [0xFF, 0xDA, scan @ ..] => return scan.windows(2).any(|pair| pair == [0xFF, 0xD9]),
            // A marker may be preceded by any number of these.
            [0xFF, 0xFF, ..] => &rest[1..],
            [0xFF, _, high, low, ..] => {
                let length = usize::from(u16::from_be_bytes([*high, *low]));
                rest.get(2 + length..).unwrap_or_default()
            }
            _ => return false,
        }
    }
}

fn in_srgb(pixels: &[u8], profile: &[u8], layout: Layout) -> Result<Vec<u8>> {
    let mut converted = vec![0; pixels.len()];
    ColorProfile::new_from_slice(profile)?
        .create_transform_8bit(
            layout,
            &ColorProfile::new_srgb(),
            layout,
            TransformOptions::default(),
        )?
        .transform(pixels, &mut converted)?;
    Ok(converted)
}

#[cfg(test)]
mod tests {
    use image::codecs::jpeg::JpegEncoder;
    use image::codecs::webp::WebPEncoder;
    use image::{GrayImage, Rgb, RgbImage, Rgba, RgbaImage};

    use super::*;

    const RED: Rgb<u8> = Rgb([250, 10, 10]);
    const BLUE: Rgb<u8> = Rgb([10, 10, 250]);

    /// A camera's, its one tag the orientation: the stored image is turned a quarter to the right
    /// to stand upright.
    const LYING_DOWN: &[u8] = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";

    fn red_then_blue() -> DynamicImage {
        RgbImage::from_fn(64, 32, |x, _| if x < 32 { RED } else { BLUE }).into()
    }

    fn jpeg(exif: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 95);
        encoder.set_exif_metadata(exif.to_vec()).unwrap();
        red_then_blue().write_with_encoder(encoder).unwrap();
        bytes
    }

    fn png(image: impl Into<DynamicImage>, profile: Option<ColorProfile>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = PngEncoder::new(&mut bytes);
        if let Some(profile) = profile {
            encoder.set_icc_profile(profile.encode().unwrap()).unwrap();
        }
        image.into().write_with_encoder(encoder).unwrap();
        bytes
    }

    fn webp(exif: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = WebPEncoder::new_lossless(Cursor::new(&mut bytes));
        encoder.set_exif_metadata(exif.to_vec()).unwrap();
        red_then_blue().write_with_encoder(encoder).unwrap();
        bytes
    }

    fn sent(bytes: &[u8]) -> DynamicImage {
        let photograph = prepared(bytes).unwrap();
        let image =
            image::load_from_memory_with_format(&photograph.png, image::ImageFormat::Png).unwrap();
        assert_eq!(
            (image.width(), image.height()),
            (photograph.size.width, photograph.size.height)
        );
        image
    }

    fn near(image: &DynamicImage, x: u32, y: u32, expected: Rgb<u8>) -> bool {
        let pixel = image.to_rgb8().get_pixel(x, y).0;
        pixel
            .iter()
            .zip(expected.0)
            .all(|(is, wanted)| is.abs_diff(wanted) <= 4)
    }

    fn refused(bytes: &[u8]) -> String {
        format!("{:#}", prepared(bytes).unwrap_err())
    }

    #[test]
    fn a_jpeg_a_png_and_a_webp_are_sent_as_a_png_of_the_same_image() {
        for (kind, bytes) in [
            ("jpeg", jpeg(b"")),
            ("png", png(red_then_blue(), None)),
            ("webp", webp(b"")),
        ] {
            let image = sent(&bytes);

            assert_eq!((image.width(), image.height()), (64, 32), "{kind}");
            assert!(near(&image, 8, 16, RED), "{kind}");
            assert!(near(&image, 56, 16, BLUE), "{kind}");
        }
    }

    #[test]
    fn a_photograph_lying_on_its_side_is_sent_upright() {
        // Some programs copy a JPEG's EXIF into a WebP with the header a JPEG gives it.
        let copied = [b"Exif\0\0", LYING_DOWN].concat();
        for (kind, bytes) in [
            ("jpeg", jpeg(LYING_DOWN)),
            ("webp", webp(LYING_DOWN)),
            ("webp copied from a jpeg", webp(&copied)),
        ] {
            let image = sent(&bytes);

            assert_eq!((image.width(), image.height()), (32, 64), "{kind}");
            assert!(near(&image, 16, 8, RED), "{kind}");
            assert!(near(&image, 16, 56, BLUE), "{kind}");
        }
    }

    #[test]
    fn a_photograph_is_resized_whole_to_the_size_it_is_sent_at() {
        let image = red_then_blue().resize_exact(100, 70, image::imageops::FilterType::Nearest);

        let image = sent(&png(image, None));

        assert_eq!((image.width(), image.height()), (96, 64));
        assert!(near(&image, 2, 32, RED));
        assert!(near(&image, 94, 32, BLUE));
    }

    #[test]
    fn the_colours_of_another_profile_are_sent_in_srgb() {
        let seen = Rgb([200, 100, 50]);
        let in_profile = |profile| sent(&png(RgbImage::from_pixel(32, 32, seen), profile));

        assert!(near(&in_profile(None), 16, 16, seen));
        assert!(near(
            &in_profile(Some(ColorProfile::new_srgb())),
            16,
            16,
            seen
        ));
        let from_p3 = in_profile(Some(ColorProfile::new_display_p3()));
        assert!(
            near(&from_p3, 16, 16, Rgb([215, 93, 31])),
            "{:?}",
            from_p3.to_rgb8().get_pixel(16, 16)
        );
    }

    #[test]
    fn a_transparency_is_sent_as_it_is_and_none_is_added() {
        let glass = RgbaImage::from_pixel(32, 32, Rgba([200, 100, 50, 128]));
        for profile in [None, Some(ColorProfile::new_display_p3())] {
            let image = sent(&png(glass.clone(), profile));

            assert_eq!(image.color(), image::ColorType::Rgba8);
            assert_eq!(image.to_rgba8().get_pixel(16, 16).0[3], 128);
        }
        assert_eq!(sent(&jpeg(b"")).color(), image::ColorType::Rgb8);
    }

    #[test]
    fn a_profile_that_is_not_of_the_images_colours_is_refused() {
        let grey = png(
            GrayImage::new(32, 32),
            Some(ColorProfile::new_gray_with_gamma(2.2)),
        );

        assert!(refused(&grey).contains("sRGB"), "{}", refused(&grey));
    }

    #[test]
    fn a_file_that_is_no_jpeg_png_or_webp_is_refused() {
        for bytes in [&b""[..], b"no image", b"GIF89a\x01\0\x01\0\0\0\0;"] {
            let err = refused(bytes);

            assert!(err.contains("JPEG, PNG or WebP"), "{err}");
        }
    }

    #[test]
    fn a_photograph_cut_before_its_end_is_refused() {
        let thumbnail_and_all = [LYING_DOWN, b"\xff\xd8\xff\xd9"].concat();
        for (kind, bytes) in [
            ("jpeg", jpeg(b"")),
            ("jpeg with a thumbnail", jpeg(&thumbnail_and_all)),
            ("png", png(red_then_blue(), None)),
            ("webp", webp(b"")),
        ] {
            assert!(prepared(&bytes).is_ok(), "{kind}");
            for kept in [bytes.len() - 12, bytes.len() / 2, 24] {
                assert!(prepared(&bytes[..kept]).is_err(), "{kind} cut at {kept}");
            }
        }
        let err = refused(&jpeg(&thumbnail_and_all)[..200]);
        assert!(err.contains("cut before its end"), "{err}");
    }

    #[test]
    fn a_jpeg_holding_more_after_its_end_or_before_a_marker_is_read() {
        let whole = jpeg(b"");
        let followed = [&whole[..], b"what a camera adds"].concat();
        let filled = [&whole[..2], b"\xff\xff", &whole[2..]].concat();

        for bytes in [followed, filled] {
            assert!(near(&sent(&bytes), 8, 16, RED));
        }
    }

    #[test]
    fn a_photograph_past_64_million_pixels_is_refused_before_it_is_decoded() {
        let sized = |width: u32, height: u32| {
            let mut bytes = png(red_then_blue(), None);
            bytes[16..20].copy_from_slice(&width.to_be_bytes());
            bytes[20..24].copy_from_slice(&height.to_be_bytes());
            let checksum = crc32fast::hash(&bytes[12..29]);
            bytes[29..33].copy_from_slice(&checksum.to_be_bytes());
            refused(&bytes)
        };

        assert!(sized(8000, 8001).contains("64 million pixels"));
        assert!(!sized(8000, 8000).contains("64 million pixels"));
    }
}
