use std::fs::OpenOptions;
use std::io::BufWriter;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::DynamicImage;
use image::ImageDecoder;
use image::ImageReader;

static EDIT_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CropRatio {
    #[default]
    Original,
    Square1x1,
    Wide16x9,
    Classic4x3,
    Portrait4x5,
}

impl CropRatio {
    pub(crate) fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Square1x1,
            2 => Self::Wide16x9,
            3 => Self::Classic4x3,
            4 => Self::Portrait4x5,
            _ => Self::Original,
        }
    }

    pub(crate) fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Self::Original => None,
            Self::Square1x1 => Some((1, 1)),
            Self::Wide16x9 => Some((16, 9)),
            Self::Classic4x3 => Some((4, 3)),
            Self::Portrait4x5 => Some((4, 5)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhotoEditSpec {
    pub rotate_cw_90: u8,
    pub flip_horizontal: bool,
    pub flip_vertical: bool,
    pub crop: CropRatio,
    pub max_dimension: Option<u32>,
    pub jpeg_quality: u8,
}

impl Default for PhotoEditSpec {
    fn default() -> Self {
        Self {
            rotate_cw_90: 0,
            flip_horizontal: false,
            flip_vertical: false,
            crop: CropRatio::Original,
            max_dimension: None,
            jpeg_quality: 92,
        }
    }
}

impl PhotoEditSpec {
    pub(crate) fn is_identity(&self) -> bool {
        (self.rotate_cw_90 % 4) == 0
            && !self.flip_horizontal
            && !self.flip_vertical
            && self.crop == CropRatio::Original
            && self.max_dimension.is_none()
    }

    /// Turns the picture as it is shown by a quarter. Flips are applied after the turn, so a
    /// mirrored picture is turned the other way round to look right.
    pub(crate) fn rotate(&mut self, clockwise: bool) {
        let mirrored = self.flip_horizontal != self.flip_vertical;
        let quarters = if clockwise == mirrored { 3 } else { 1 };
        self.rotate_cw_90 = (self.rotate_cw_90 + quarters) % 4;
    }

    pub(crate) fn quality_preset(&mut self, index: u32) {
        match index {
            1 => {
                self.max_dimension = Some(1920);
                self.jpeg_quality = 90;
            }
            2 => {
                self.max_dimension = Some(1280);
                self.jpeg_quality = 82;
            }
            3 => {
                self.max_dimension = Some(960);
                self.jpeg_quality = 72;
            }
            _ => {
                self.max_dimension = None;
                self.jpeg_quality = 92;
            }
        }
    }
}

fn next_edit_output_path() -> Option<PathBuf> {
    let seq = EDIT_SEQ.fetch_add(1, Ordering::Relaxed);
    // Only the app's private temp directory: never a shared, predictable one.
    let base = crate::TEMP_DIR.get().cloned().or_else(test_temp_dir)?;
    Some(base.join(format!(
        "edited_photo_{}_{}_{}.jpg",
        std::process::id(),
        seq,
        gtk::glib::uuid_string_random()
    )))
}

#[cfg(test)]
fn test_temp_dir() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("apsis-messenger-edit-{}", std::process::id()));
    crate::utils::ensure_private_dir(&dir).ok()?;
    Some(dir)
}

#[cfg(not(test))]
fn test_temp_dir() -> Option<PathBuf> {
    None
}

pub(crate) fn apply_photo_edits_to_temp(
    input_path: &str,
    spec: &PhotoEditSpec,
) -> Result<(String, i32, i32), String> {
    let mut reader = ImageReader::open(input_path)
        .map_err(|e| format!("Could not open image: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("Could not detect image format: {e}"))?;
    reader.limits(crate::utils::decode_limits());
    // The edits apply to the photo as it is shown: a phone stores it as the sensor saw it, with
    // a note on how to turn it, and the edited copy has no such note.
    let mut img = reader
        .into_decoder()
        .and_then(|mut decoder| {
            // A decoder only looks at the width and the height; `ImageReader::decode` does this.
            crate::utils::decode_limits().reserve(decoder.total_bytes())?;
            let orientation = decoder.orientation()?;
            let mut img = DynamicImage::from_decoder(decoder)?;
            img.apply_orientation(orientation);
            Ok(img)
        })
        .map_err(|e| format!("Could not decode image: {e}"))?;

    match spec.rotate_cw_90 % 4 {
        1 => img = img.rotate90(),
        2 => img = img.rotate180(),
        3 => img = img.rotate270(),
        _ => {}
    }

    if spec.flip_horizontal {
        img = img.fliph();
    }
    if spec.flip_vertical {
        img = img.flipv();
    }

    if let Some((rw, rh)) = spec.crop.ratio() {
        let w = img.width();
        let h = img.height();
        if w > 0 && h > 0 {
            let (crop_w, crop_h) = if u64::from(w) * u64::from(rh) > u64::from(h) * u64::from(rw) {
                let target_w = ((u64::from(h) * u64::from(rw)) / u64::from(rh)) as u32;
                (target_w.max(1).min(w), h)
            } else {
                let target_h = ((u64::from(w) * u64::from(rh)) / u64::from(rw)) as u32;
                (w, target_h.max(1).min(h))
            };
            let x = (w.saturating_sub(crop_w)) / 2;
            let y = (h.saturating_sub(crop_h)) / 2;
            img = img.crop_imm(x, y, crop_w, crop_h);
        }
    }

    if let Some(max_dim) = spec.max_dimension {
        let max_dim = max_dim.max(64);
        if img.width() > max_dim || img.height() > max_dim {
            img = img.resize(max_dim, max_dim, FilterType::Lanczos3);
        }
    }

    let width = img.width() as i32;
    let height = img.height() as i32;
    // JPEG has no transparency: what was see-through becomes white, not black.
    if img.color().has_alpha() {
        let mut page = image::RgbaImage::from_pixel(img.width(), img.height(), image::Rgba([255; 4]));
        image::imageops::overlay(&mut page, &img, 0, 0);
        img = page.into();
    }
    let rgb = img.to_rgb8();
    let out_path = next_edit_output_path()
        .ok_or_else(|| "No private temporary directory for the edited image".to_string())?;
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&out_path)
        .map_err(|e| format!("Could not create edited image file: {e}"))?;
    let mut writer = BufWriter::new(file);
    let quality = spec.jpeg_quality.clamp(55, 100);
    let mut encoder = JpegEncoder::new_with_quality(&mut writer, quality);
    encoder
        .encode_image(&rgb)
        .map_err(|e| format!("Could not encode edited JPEG: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("Could not write the edited image: {e}"))?;

    Ok((out_path.to_string_lossy().into_owned(), width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use image::RgbImage;

    fn make_test_png(w: u32, h: u32) -> PathBuf {
        let mut img = RgbImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = Rgb([(x % 255) as u8, (y % 255) as u8, 128]);
        }
        let path = std::env::temp_dir().join(format!(
            "messenger_editor_test_{}_{}x{}.png",
            std::process::id(),
            w,
            h
        ));
        img.save(&path).expect("save test png");
        path
    }

    #[test]
    fn identity_check_tracks_modifications() {
        let mut spec = PhotoEditSpec::default();
        assert!(spec.is_identity());
        spec.rotate_cw_90 = 4;
        assert!(spec.is_identity());
        spec.rotate_cw_90 = 1;
        assert!(!spec.is_identity());
        spec.rotate_cw_90 = 0;
        spec.crop = CropRatio::Square1x1;
        assert!(!spec.is_identity());
    }

    #[test]
    fn rotate_crop_and_resize_dimensions_are_exact() {
        let src = make_test_png(400, 200);
        let src_str = src.to_string_lossy().to_string();

        // 90 deg CW swaps 400x200 -> 200x400
        let spec_rot = PhotoEditSpec {
            rotate_cw_90: 1,
            ..Default::default()
        };
        let (out1, w1, h1) = apply_photo_edits_to_temp(&src_str, &spec_rot).expect("rotate");
        assert_eq!((w1, h1), (200, 400));
        let _ = std::fs::remove_file(out1);

        // 1:1 square crop + 120px max dim -> 120x120
        let spec_sq = PhotoEditSpec {
            crop: CropRatio::Square1x1,
            max_dimension: Some(120),
            jpeg_quality: 80,
            ..Default::default()
        };
        let (out2, w2, h2) = apply_photo_edits_to_temp(&src_str, &spec_sq).expect("crop+resize");
        assert_eq!((w2, h2), (120, 120));
        let _ = std::fs::remove_file(out2);
        let _ = std::fs::remove_file(src);
    }

    /// Applies `spec` to `bytes` and returns the size and the colour of each corner
    /// (top left, top right, bottom left, bottom right).
    fn edit(name: &str, bytes: &[u8], spec: &PhotoEditSpec) -> ((i32, i32), [[u8; 3]; 4]) {
        let src = std::env::temp_dir().join(format!("messenger_editor_{}_{name}", std::process::id()));
        std::fs::write(&src, bytes).unwrap();
        let (out, w, h) = apply_photo_edits_to_temp(&src.to_string_lossy(), spec).expect("edit");
        let img = image::open(&out).unwrap().to_rgb8();
        let (r, b) = (img.width() - 4, img.height() - 4);
        let corners = [(3, 3), (r, 3), (3, b), (r, b)].map(|(x, y)| {
            // JPEG is not exact: round to full steps.
            img.get_pixel(x, y).0.map(|v| if v > 127 { 255 } else { 0 })
        });
        let _ = std::fs::remove_file(out);
        let _ = std::fs::remove_file(src);
        ((w, h), corners)
    }

    /// 64x32, white with a red top left corner, as the bytes of a file of `format`.
    fn marked_picture(format: image::ImageFormat) -> Vec<u8> {
        let mut img = RgbImage::from_pixel(64, 32, Rgb([255, 255, 255]));
        for (x, y) in (0..16).flat_map(|x| (0..16).map(move |y| (x, y))) {
            img.put_pixel(x, y, Rgb([255, 0, 0]));
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    const RED: [u8; 3] = [255, 0, 0];
    const WHITE: [u8; 3] = [255, 255, 255];

    #[test]
    fn a_phone_photo_is_edited_the_way_it_is_shown() {
        // Orientation 6: show it turned right by a quarter. The segment goes behind the first
        // two bytes of the JPEG: marker, length, "Exif", a TIFF header and one tag.
        let mut jpeg = marked_picture(image::ImageFormat::Jpeg);
        let mut exif = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
        exif.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
        jpeg.splice(2..2, exif);
        let spec = PhotoEditSpec { max_dimension: Some(1280), ..Default::default() };
        assert_eq!(edit("exif.jpg", &jpeg, &spec), ((32, 64), [WHITE, RED, WHITE, WHITE]));
    }

    #[test]
    fn turning_a_mirrored_picture_turns_what_is_shown() {
        let png = marked_picture(image::ImageFormat::Png);
        // Mirrored, the mark is top right; turned right from there it is bottom right.
        let mut spec = PhotoEditSpec { flip_horizontal: true, ..Default::default() };
        assert_eq!(edit("flip.png", &png, &spec).1, [WHITE, RED, WHITE, WHITE]);
        spec.rotate(true);
        assert_eq!(edit("right.png", &png, &spec).1, [WHITE, WHITE, WHITE, RED]);
        spec.rotate(false);
        spec.rotate(false);
        assert_eq!(edit("left.png", &png, &spec).1, [RED, WHITE, WHITE, WHITE]);
    }

    #[test]
    fn a_picture_that_would_fill_the_memory_is_refused() {
        // 16000x16000 in colour is 768 MB. Only the head of the file is there.
        let mut bytes = std::io::Cursor::new(Vec::new());
        RgbImage::new(1, 1).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let mut png = bytes.into_inner();
        for at in [16, 20] {
            png[at..at + 4].copy_from_slice(&16_000u32.to_be_bytes());
        }
        let mut crc = flate2::Crc::new();
        crc.update(&png[12..29]);
        png[29..33].copy_from_slice(&crc.sum().to_be_bytes());
        let src = std::env::temp_dir().join(format!("messenger_editor_huge_{}.png", std::process::id()));
        std::fs::write(&src, png).unwrap();
        let spec = PhotoEditSpec { rotate_cw_90: 1, ..Default::default() };
        let error = apply_photo_edits_to_temp(&src.to_string_lossy(), &spec).unwrap_err();
        let _ = std::fs::remove_file(src);
        assert!(error.contains("limit"), "{error}");
    }

    #[test]
    fn transparent_areas_become_white() {
        let img = image::RgbaImage::from_pixel(64, 32, image::Rgba([0, 0, 0, 0]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let spec = PhotoEditSpec { rotate_cw_90: 1, ..Default::default() };
        assert_eq!(edit("clear.png", png.get_ref(), &spec).1, [WHITE; 4]);
    }
}
