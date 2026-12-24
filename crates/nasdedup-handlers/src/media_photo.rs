//! Photos and other pictures: size, when and with what they were taken, and a very small copy by
//! which other versions are found (`nasdedup_core::photos`).
//!
//! JPEG, HEIC, PNG and WebP. A JPEG is decoded at an eighth of its size, which is all that is
//! needed and far quicker, and of a HEIC the preview that phones put in it is taken. The copy is
//! turned the way the picture is to be shown. Where a photo was taken is not noted,
//! only whether it says so. A picture is small enough to be held in memory; one that is not
//! is left alone. No decoder may start threads, which the confined helper forbids.

use std::io::{Cursor, Read};

use anyhow::{anyhow, bail, Context, Result};
use nasdedup_core::handler::{Confidence, Handler, IndexCtx, Look, LookKind, ReadSeek};
use nasdedup_core::photos::{Facts, Small};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::{DecoderOptions, JpegScale};

/// The largest file that is looked at.
const LARGEST: u64 = 128 << 20;
/// More than any camera makes; decoding a larger one would take gigabytes.
const MAX_PIXELS: u64 = 250_000_000;
/// Icons and the like say nothing at this size.
const MIN_SIDE: u32 = 160;
/// How wide a preview has to be.
const PREVIEW: u32 = 128;

const ENDINGS: [&str; 8] = ["jpg", "jpeg", "jpe", "png", "heic", "heif", "hif", "webp"];

pub struct Photo;

#[derive(Clone, Copy)]
enum Format {
    Jpeg,
    Png,
    Heic,
    WebP,
}

fn format(head: &[u8]) -> Option<Format> {
    let brand = head.get(8..12).unwrap_or_default();
    match head.get(..12)? {
        [0xFF, 0xD8, 0xFF, ..] => Some(Format::Jpeg),
        [0x89, b'P', b'N', b'G', ..] => Some(Format::Png),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => Some(Format::WebP),
        [_, _, _, _, b'f', b't', b'y', b'p', ..]
            if [b"heic", b"heix", b"mif1", b"msf1", b"heim", b"heis"]
                .iter()
                .any(|b| brand == &b[..]) =>
        {
            Some(Format::Heic)
        }
        _ => None,
    }
}

impl Handler for Photo {
    fn id(&self) -> &str {
        "photo"
    }

    fn version(&self) -> u32 {
        1
    }

    fn holds_files(&self) -> bool {
        false
    }

    fn streams(&self) -> bool {
        true
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        let named = crate::by_extension(name, &ENDINGS);
        match format(head) {
            Some(_) if named != Confidence::No => Confidence::Yes,
            _ => named,
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut file = Vec::new();
        src.take(LARGEST + 1).read_to_end(&mut file)?;
        if file.len() as u64 > LARGEST {
            bail!("it is too large to be looked at");
        }
        let seen = match format(&file).context("it is no picture")? {
            Format::Jpeg => jpeg(&file)?,
            Format::Png => png(&file)?,
            Format::Heic => heic(file)?,
            Format::WebP => webp(&file)?,
        };
        let Some((facts, small)) = seen else {
            return Ok(());
        };
        ctx.emit_look(Look {
            kind: LookKind::Photo,
            facts: serde_json::to_string(&facts)?,
            print: small.print(),
        });
        Ok(())
    }
}

type Seen = Option<(Facts, Small)>;

fn worth_it(width: u32, height: u32) -> Result<bool> {
    if width as u64 * height as u64 > MAX_PIXELS {
        bail!("it is too large to be looked at");
    }
    Ok(width.min(height) >= MIN_SIDE)
}

/// Put together what was read of a picture. `turned` is how the camera was held, as EXIF says.
fn seen(format: &str, (width, height): (u32, u32), shot: Shot, small: Small, turned: u32) -> Seen {
    let sideways = (5..=8).contains(&turned);
    let (width, height) = match sideways {
        true => (height, width),
        false => (width, height),
    };
    let facts = Facts {
        format: format.into(),
        width,
        height,
        grey: small.is_grey(),
        ..shot.facts
    };
    Some((facts, small.turned(turned)))
}

fn jpeg(file: &[u8]) -> Result<Seen> {
    let options = |scale| {
        DecoderOptions::default()
            .jpeg_set_out_colorspace(ColorSpace::RGB)
            .set_max_width(65_535)
            .set_max_height(65_535)
            .jpeg_set_scale(scale)
    };
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(file), options(None));
    decoder.decode_headers().map_err(|e| anyhow!("{e:?}"))?;
    let (width, height) = decoder.dimensions().context("it has no size")?;
    let whole = (width as u32, height as u32);
    if !worth_it(whole.0, whole.1)? {
        return Ok(None);
    }
    let shot = decoder.exif().map(|b| Shot::read(b)).unwrap_or_default();
    let quality = steps(file).and_then(|steps| quality(&steps));
    let scale = match width.min(height) / PREVIEW as usize {
        0 | 1 => None,
        2 | 3 => Some(JpegScale::Half),
        4..=7 => Some(JpegScale::Quarter),
        _ => Some(JpegScale::Eighth),
    };
    let decode = |scale| -> Result<(usize, Vec<u8>)> {
        let cursor = ZCursor::new(file);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(cursor, options(scale));
        let pixels = decoder.decode().map_err(|e| anyhow!("{e:?}"))?;
        let size = decoder.output_dimensions().context("it has no size")?;
        Ok((size.0, pixels))
    };
    // Not every kind can be decoded smaller.
    let (across, pixels) = match decode(scale) {
        Err(_) if scale.is_some() => decode(None)?,
        decoded => decoded?,
    };
    let small = Small::of(across, pixels.chunks_exact(3).map(|p| [p[0], p[1], p[2]]));
    let turned = shot.turned;
    let mut out = seen("JPEG", whole, shot, small, turned);
    if let Some((facts, _)) = &mut out {
        facts.quality = quality;
    }
    Ok(out)
}

/// The steps the brightness is rounded to, from the first table in the file.
fn steps(file: &[u8]) -> Option<Vec<u32>> {
    let mut at = 2;
    for _ in 0..100 {
        let head = file.get(at..at + 5)?;
        let size = u16::from_be_bytes([head[2], head[3]]) as usize;
        match (head[1], head[4] >> 4) {
            (0xDB, 0) => {
                return Some(
                    file.get(at + 5..at + 69)?
                        .iter()
                        .map(|b| *b as u32)
                        .collect(),
                )
            }
            (0xDA, _) => return None,
            _ => at += 2 + size,
        }
    }
    None
}

/// The number that programs offer when they save a JPEG, by how coarse its steps are: those of
/// quality 50 add up to 3687.
fn quality(steps: &[u32]) -> Option<u32> {
    let sum: u32 = steps.iter().sum();
    let scale = sum as f64 * 100.0 / 3687.0;
    let quality = match scale {
        s if s <= 0.0 => return None,
        s if s <= 100.0 => (200.0 - s) / 2.0,
        s => 5000.0 / s,
    };
    Some(quality.round().clamp(1.0, 100.0) as u32)
}

fn png(file: &[u8]) -> Result<Seen> {
    let limits = png::Limits { bytes: 1 << 30 };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(file), limits);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    let whole = (info.width, info.height);
    let shot = info.exif_metadata.as_deref().map(Shot::read);
    let shot = shot.unwrap_or_default();
    if !worth_it(whole.0, whole.1)? {
        return Ok(None);
    }
    let size = reader.output_buffer_size().context("it is too large")?;
    let mut all = vec![0; size];
    reader.next_frame(&mut all)?;
    let samples = reader.output_color_type().0.samples();
    // What is not there is shown on white.
    let on_white = |v: u8, a: u8| (v as u32 * a as u32 / 255) as u8 + (255 - a);
    let pixels = all.chunks_exact(samples).map(|p| match samples {
        1 => [p[0]; 3],
        2 => [on_white(p[0], p[1]); 3],
        3 => [p[0], p[1], p[2]],
        _ => [0, 1, 2].map(|i| on_white(p[i], p[3])),
    });
    let small = Small::of(whole.0 as usize, pixels);
    let turned = shot.turned;
    Ok(seen("PNG", whole, shot, small, turned))
}

fn webp(file: &[u8]) -> Result<Seen> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(file))?;
    decoder.set_memory_limit(1 << 30);
    let whole = decoder.dimensions();
    if !worth_it(whole.0, whole.1)? {
        return Ok(None);
    }
    let shot = decoder.exif_metadata().ok().flatten();
    let shot = shot.map(|b| Shot::read(&b)).unwrap_or_default();
    let size = decoder.output_buffer_size().context("it is too large")?;
    let mut all = vec![0; size];
    decoder.read_image(&mut all)?;
    let samples = if decoder.has_alpha() { 4 } else { 3 };
    let pixels = all.chunks_exact(samples).map(|p| [p[0], p[1], p[2]]);
    let small = Small::of(whole.0 as usize, pixels);
    let turned = shot.turned;
    Ok(seen("WebP", whole, shot, small, turned))
}

fn heic(mut file: Vec<u8>) -> Result<Seen> {
    let failed = |e: heic_rs::Error| anyhow!("{e}");
    let info = heic_rs::probe(&file).map_err(failed)?;
    if !worth_it(info.width, info.height)? {
        return Ok(None);
    }
    let (shot, preview) = {
        let inside = heic_rs::context::Context::open(&file).map_err(failed)?;
        let main = inside.meta.primary;
        let shot = inside.exif(main).ok().flatten();
        let shot = shot.map(Shot::read).unwrap_or_default();
        let refs = &inside.meta.refs;
        let kind = heic_rs::meta::iref::RefKind::Thmb;
        let previews = heic_rs::meta::iref::sources(refs, main, kind);
        let wide = |id: &u32| {
            let props = inside.props(*id).ok()?;
            let (width, height) = inside.coded_size(*id, &props).ok()?;
            (width.min(height) >= PREVIEW).then_some((width, *id))
        };
        (shot, previews.iter().filter_map(wide).min())
    };
    // The decoder only gives the main picture, so the preview is made that.
    let preview = preview.and_then(|(_, id)| {
        let was = file.clone();
        let small = make_main(&mut file, id)
            .then(|| pixels_of(&file).ok())
            .flatten();
        if small.is_none() {
            file = was;
        }
        small
    });
    let small = match preview {
        Some(small) => small,
        None => pixels_of(&file)?,
    };
    // Its own marks turn it, and EXIF says the same again.
    Ok(seen("HEIC", (info.width, info.height), shot, small, 1))
}

fn pixels_of(heic: &[u8]) -> Result<Small> {
    let options = heic_rs::DecodeOptions::default()
        .with_alpha(false)
        .with_threads(Some(1))
        .with_max_pixels(Some(MAX_PIXELS));
    let image = heic_rs::decode(heic, &options).map_err(|e| anyhow!("{e}"))?;
    let pixels = image.data.chunks_exact(3).map(|p| [p[0], p[1], p[2]]);
    Ok(Small::of(image.width as usize, pixels))
}

/// Write another number into the box that says which picture is the main one.
fn make_main(file: &mut [u8], id: u32) -> bool {
    let end = file.len().min(4 << 20);
    let Some(at) = file[..end].windows(4).position(|w| w == b"pitm") else {
        return false;
    };
    // Behind the name: a version, three flags, and the number in two bytes or four.
    let long = file.get(at + 4).is_some_and(|v| *v > 0);
    let number = id.to_be_bytes();
    let number = if long { &number[..] } else { &number[2..] };
    match file.get_mut(at + 8..at + 8 + number.len()) {
        Some(place) if long || id <= u16::MAX as u32 => {
            place.copy_from_slice(number);
            true
        }
        _ => false,
    }
}

/// What the camera noted.
struct Shot {
    /// One is upright.
    turned: u32,
    facts: Facts,
}

impl Default for Shot {
    fn default() -> Self {
        Shot {
            turned: 1,
            facts: Facts::default(),
        }
    }
}

impl Shot {
    fn read(raw: &[u8]) -> Self {
        let raw = raw.strip_prefix(b"Exif\0\0").unwrap_or(raw);
        let Ok(exif) = exif::Reader::new().read_raw(raw.to_vec()) else {
            return Shot::default();
        };
        let field = |tag| exif.get_field(tag, exif::In::PRIMARY);
        let text = |tag| {
            let exif::Value::Ascii(parts) = &field(tag)?.value else {
                return None;
            };
            let text = String::from_utf8_lossy(parts.first()?);
            let text: String = text.trim_matches(['\0', ' ']).chars().take(80).collect();
            (!text.is_empty()).then_some(text)
        };
        let (make, model) = (text(exif::Tag::Make), text(exif::Tag::Model));
        // Many say who made it in both.
        let camera = match (make, model) {
            (Some(make), Some(model)) if !model.starts_with(&make) => {
                Some(format!("{make} {model}"))
            }
            (make, model) => model.or(make),
        };
        let part = text(exif::Tag::SubSecTimeOriginal).and_then(|t| {
            let digits: String = t.chars().take_while(char::is_ascii_digit).take(3).collect();
            format!("{digits:0<3}")
                .parse()
                .ok()
                .filter(|_| !digits.is_empty())
        });
        Shot {
            turned: field(exif::Tag::Orientation)
                .and_then(|f| f.value.get_uint(0))
                .filter(|n| (1..=8).contains(n))
                .unwrap_or(1),
            facts: Facts {
                taken: text(exif::Tag::DateTimeOriginal).and_then(|t| seconds(&t)),
                taken_ms: part,
                camera,
                place: field(exif::Tag::GPSLatitude).is_some(),
                edited_with: text(exif::Tag::Software).filter(|s| is_editor(s)),
                ..Facts::default()
            },
        }
    }
}

/// Cameras write their own version there too.
fn is_editor(software: &str) -> bool {
    let known = [
        "photoshop",
        "lightroom",
        "snapseed",
        "gimp",
        "picasa",
        "affinity",
        "capture one",
        "darktable",
        "rawtherapee",
        "paint",
        "pixelmator",
        "vsco",
        "luminar",
        "photoscape",
        "acdsee",
        "dxo",
        "instagram",
        "facetune",
        "photos ",
        "irfanview",
        "digikam",
    ];
    let software = software.to_lowercase();
    known.iter().any(|k| software.contains(k))
}

/// `2022:02:15 14:07:20`, by the clock of the camera.
fn seconds(text: &str) -> Option<i64> {
    let parts: Option<Vec<i64>> = text.split([':', ' ']).map(|p| p.parse().ok()).collect();
    let [year, month, day, hour, minute, second] = parts?[..] else {
        return None;
    };
    // One that was never set begins in the year of its making.
    let ns = crate::on_the_clock([year, month, day], [hour, minute, second])?;
    Some(ns / 1_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_and_the_quality_are_read() {
        assert_eq!(seconds("1970:01:02 00:00:03"), Some(86_403));
        assert_eq!(seconds("0000:00:00 00:00:00"), None);
        assert_eq!(seconds("yesterday"), None);
        assert_eq!(quality(&[3687]), Some(50));
        assert_eq!(quality(&[1475]), Some(80));
        assert!(is_editor("Adobe Photoshop Lightroom 6.1") && !is_editor("17.1.2"));
    }

    /// A picture that is as phones write it: with a preview in it.
    #[test]
    fn a_preview_is_taken_for_the_picture_of_a_heic() {
        let data = (0..200 * 160u32).flat_map(|i| [(i % 200) as u8, (i / 200) as u8, 90]);
        let image = heic_rs::Image {
            data: data.collect(),
            width: 200,
            height: 160,
            layout: heic_rs::PixelLayout::Rgb8,
        };
        let mut file = heic_rs::encode(&image, &heic_rs::EncodeOptions::lossy(70)).unwrap();
        let main = heic_rs::context::Context::open(&file).unwrap().meta.primary;
        assert!(make_main(&mut file, main + 40));
        assert_eq!(
            heic_rs::context::Context::open(&file).unwrap().meta.primary,
            main + 40
        );
        assert!(make_main(&mut file, main));
        let (facts, small) = heic(file).unwrap().unwrap();
        assert_eq!(
            (facts.width, facts.height, facts.format.as_str()),
            (200, 160, "HEIC")
        );
        assert_eq!(small.print().len(), 288);
    }
}
