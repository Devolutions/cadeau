//! What both types of files tell about pictures: their shape, their rotation and their colours.

use xmf_mp4::file::{
    CleanAperture, ContentLight, MasteringDisplay, Ratio, SampleEntry, StereoLayout, Track as Mp4Track,
};
use xmf_webm::{
    Chromaticity, Colour, Cropping, Dimensions, DisplayUnit, MasteringMetadata, Projection, StereoMode, VideoSettings,
};

/// Code of H.273 for what is not known.
const UNKNOWN: u16 = 2;
const LIMITED_RANGE: u64 = 1;
const FULL_RANGE: u64 = 2;

/// Units of MP4 files for a position on the diagram of colours, and for cd/m².
const CHROMATICITY_UNITS: f32 = 50_000.0;
const LUMINANCE_UNITS: f32 = 10_000.0;

/// The highest numbers of HDR metadata that our reader and libwebm accept. A screen of 10000 cd/m2, which is usual, is just above.
const MAX_LUMINANCE: f32 = 9999.989;
const MAX_MIN_LUMINANCE: f32 = 999.9998;

/// Returns the settings of pictures for an MP4 file, and how much they turn to the right.
pub(super) fn to_mp4(video: &VideoSettings) -> (xmf_mp4::file::VideoSettings, u32) {
    let size = xmf_mp4::Dimensions::new(video.size.width, video.size.height);
    let mut settings = xmf_mp4::file::VideoSettings::new(size);
    let Cropping {
        top,
        bottom,
        left,
        right,
    } = video.cropping;
    if video.cropping != Cropping::default() {
        settings.clean_aperture = CleanAperture::cropped(size, [left, top, right, bottom]);
    }
    let width = video.size.width.saturating_sub(left.saturating_add(right));
    let height = video.size.height.saturating_sub(top.saturating_add(bottom));
    settings.pixel_aspect_ratio = video
        .display_size
        .filter(|_| video.display_unit != DisplayUnit::Unknown)
        .and_then(|display| {
            let x = u64::from(display.width) * u64::from(height);
            let y = u64::from(display.height) * u64::from(width);
            to_ratio(x, y)
        });
    // An MP4 file cannot tell that the picture for the right eye comes first.
    settings.stereo_layout = match video.stereo_mode {
        StereoMode::SideBySideLeftFirst => Some(StereoLayout::SideBySide),
        StereoMode::TopBottomLeftFirst => Some(StereoLayout::TopBottom),
        _ => None,
    };
    if let Some(colour) = &video.colour {
        settings.colour = colour_to_mp4(colour);
        settings.mastering_display = colour.mastering_metadata.as_ref().and_then(mastering_to_mp4);
        let limit = |value: Option<u64>| u16::try_from(value.unwrap_or(0)).unwrap_or(u16::MAX);
        let light = ContentLight {
            max_content: limit(colour.max_cll),
            max_average: limit(colour.max_fall),
        };
        settings.content_light = (light.max_content > 0 || light.max_average > 0).then_some(light);
    }
    let rotation = video.projection.as_ref().map_or(0, rotation_of);
    (settings, rotation)
}

/// Returns a ratio with small numbers, or `None` if both are the same, or if one is zero.
fn to_ratio(x: u64, y: u64) -> Option<Ratio> {
    if x == y || x == 0 || y == 0 {
        return None;
    }
    let (mut a, mut b) = (x, y);
    while b > 0 {
        (a, b) = (b, a % b);
    }
    let (mut x, mut y) = (x / a, y / a);
    while x > u64::from(u32::MAX) || y > u64::from(u32::MAX) {
        (x, y) = (x.div_ceil(2), y.div_ceil(2));
    }
    Some((u32::try_from(x).ok()?, u32::try_from(y).ok()?))
}

/// Only a flat video can turn in an MP4 file, by a quarter of a turn. The angle of Matroska is to the left.
fn rotation_of(projection: &Projection) -> u32 {
    let is_flat = projection.kind == 0 && projection.pose_yaw == 0.0 && projection.pose_pitch == 0.0;
    [90, 180, 270]
        .into_iter()
        .find(|rotation| is_flat && (projection.pose_roll.rem_euclid(360.0) - angle_of(*rotation)).abs() < 0.5)
        .unwrap_or(0)
}

/// Returns the angle of Matroska for a rotation to the right, from 0 to 360.
fn angle_of(rotation: u32) -> f32 {
    match rotation {
        90 => 270.0,
        180 => 180.0,
        270 => 90.0,
        _ => 0.0,
    }
}

fn colour_to_mp4(colour: &Colour) -> Option<xmf_mp4::Colour> {
    let code = |value: Option<u64>| value.and_then(|value| u16::try_from(value).ok()).unwrap_or(UNKNOWN);
    let colour = xmf_mp4::Colour {
        primaries: code(colour.primaries),
        transfer_characteristics: code(colour.transfer_characteristics),
        matrix_coefficients: code(colour.matrix_coefficients),
        is_full_range: colour.range == Some(FULL_RANGE),
    };
    let is_known = [
        colour.primaries,
        colour.transfer_characteristics,
        colour.matrix_coefficients,
    ] != [UNKNOWN; 3];
    (is_known || colour.is_full_range).then_some(colour)
}

fn mastering_to_mp4(metadata: &MasteringMetadata) -> Option<MasteringDisplay> {
    let point = |point: Option<Chromaticity>| {
        let point = point?;
        let to_units = |value| u16::try_from(to_units(value, CHROMATICITY_UNITS)).unwrap_or(u16::MAX);
        Some([point.x, point.y].map(to_units))
    };
    let max_luminance = metadata.luminance_max.map(|value| match value {
        value if value >= MAX_LUMINANCE => 10_000.0,
        value => value,
    });
    Some(MasteringDisplay {
        primaries: [point(metadata.red)?, point(metadata.green)?, point(metadata.blue)?],
        white_point: point(metadata.white_point)?,
        max_luminance: to_units(max_luminance?, LUMINANCE_UNITS),
        min_luminance: to_units(metadata.luminance_min?, LUMINANCE_UNITS),
    })
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // The values that are too large stop at the limit.
fn to_units(value: f32, units: f32) -> u32 {
    (f64::from(value) * f64::from(units)).round() as u32
}

/// Sets what the track of an MP4 file tells about its pictures.
pub(super) fn set_from_mp4(video: &mut VideoSettings, track: &Mp4Track, entry: &SampleEntry) {
    let size = video.size;
    if let Some(cropping) = entry.clean_aperture().and_then(|aperture| cropping_of(size, &aperture)) {
        video.cropping = cropping;
    }
    let width = size.width - video.cropping.left - video.cropping.right;
    let height = size.height - video.cropping.top - video.cropping.bottom;
    let ratio = entry.pixel_aspect_ratio().or_else(|| ratio_of_display(track, size));
    if let Some((x, y)) = ratio.filter(|(x, y)| x != y) {
        let width = u64::from(width) * u64::from(x) / u64::from(y.max(1));
        let width = u32::try_from(width.max(1)).unwrap_or(u32::MAX);
        video.display_size = Some(Dimensions::new(width, height));
    }
    video.stereo_mode = match entry.stereo_layout() {
        Some(StereoLayout::SideBySide) => StereoMode::SideBySideLeftFirst,
        Some(StereoLayout::TopBottom) => StereoMode::TopBottomLeftFirst,
        _ => StereoMode::Mono,
    };
    video.colour = colour_to_matroska(entry);
    video.projection = track
        .display
        .rotation()
        .filter(|rotation| *rotation != 0)
        .map(|rotation| {
            // Matroska writes the angles from -180 to 180.
            let angle = angle_of(rotation);
            Projection {
                kind: 0,
                private_data: Vec::new(),
                pose_yaw: 0.0,
                pose_pitch: 0.0,
                pose_roll: if angle > 180.0 { angle - 360.0 } else { angle },
            }
        });
}

/// Older files only tell the shape of the pixels with the size of the track.
fn ratio_of_display(track: &Mp4Track, size: Dimensions) -> Option<Ratio> {
    let (width, height) = (
        u64::from(track.display.width >> 16),
        u64::from(track.display.height >> 16),
    );
    let expected = u64::from(size.width) * height / u64::from(size.height.max(1));
    let is_other = width > 0 && height > 0 && width.abs_diff(expected) > 1;
    is_other
        .then(|| to_ratio(width * u64::from(size.height), height * u64::from(size.width)))
        .flatten()
}

fn cropping_of(size: Dimensions, aperture: &CleanAperture) -> Option<Cropping> {
    /// Returns what is hidden on both sides of a length. The offset is from the middle to the middle.
    fn hidden(length: u32, (shown, unit): Ratio, (offset, offset_unit): (i32, u32)) -> Option<(u32, u32)> {
        let shown = f64::from(shown) / f64::from(unit);
        let offset = f64::from(offset) / f64::from(offset_unit);
        let before = (f64::from(length) - shown) / 2.0 + offset;
        let after = f64::from(length) - shown - before;
        let limits = 0.0..f64::from(length);
        let is_valid = shown >= 1.0 && limits.contains(&before) && limits.contains(&after);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // They are inside of the picture.
        is_valid.then_some((before as u32, after as u32))
    }

    let (left, right) = hidden(size.width, aperture.width, aperture.horizontal_offset)?;
    let (top, bottom) = hidden(size.height, aperture.height, aperture.vertical_offset)?;
    Some(Cropping {
        top,
        bottom,
        left,
        right,
    })
}

fn colour_to_matroska(entry: &SampleEntry) -> Option<Colour> {
    let mut output = Colour::default();
    if let Some(colour) = entry.colour() {
        output.primaries = Some(colour.primaries.into());
        output.transfer_characteristics = Some(colour.transfer_characteristics.into());
        output.matrix_coefficients = Some(colour.matrix_coefficients.into());
        output.range = Some(if colour.is_full_range {
            FULL_RANGE
        } else {
            LIMITED_RANGE
        });
    }
    if let Some(light) = entry.content_light() {
        output.max_cll = Some(light.max_content.into());
        output.max_fall = Some(light.max_average.into());
    }
    // Colours cannot be above 1.
    let is_valid = |display: &MasteringDisplay| {
        let values = display.primaries.iter().chain([&display.white_point]).flatten();
        values.copied().all(|value| f32::from(value) <= CHROMATICITY_UNITS)
    };
    output.mastering_metadata = entry.mastering_display().filter(is_valid).map(|display| {
        let point = |[x, y]: [u16; 2]| {
            Some(Chromaticity {
                x: f32::from(x) / CHROMATICITY_UNITS,
                y: f32::from(y) / CHROMATICITY_UNITS,
            })
        };
        #[allow(clippy::cast_precision_loss)] // Nobody sees the difference.
        let luminance = |value: u32, limit: f32| Some((value as f32 / LUMINANCE_UNITS).min(limit));
        let [red, green, blue] = display.primaries.map(point);
        let mut metadata = MasteringMetadata::default();
        (metadata.red, metadata.green, metadata.blue) = (red, green, blue);
        metadata.white_point = point(display.white_point);
        metadata.luminance_max = luminance(display.max_luminance, MAX_LUMINANCE);
        metadata.luminance_min = luminance(display.min_luminance, MAX_MIN_LUMINANCE);
        metadata
    });
    (output != Colour::default()).then_some(output)
}
