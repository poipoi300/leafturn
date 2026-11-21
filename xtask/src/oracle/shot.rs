//! Decode the colour strips in a PNG exported from NeeView's view.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::ops::{Add, Div, Mul, Sub};

use image::{ImageFormat, ImageReader, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};

use super::Error;

/// Which part of the original fixture image is visible.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Half {
    /// Both strips of the same page are visible.
    Whole,
    /// The original left half is visible.
    Left,
    /// The original right half is visible.
    Right,
}

/// The marks recovered for one visible page.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VisiblePage {
    /// Stable page ID from the fixture, independent of sort order.
    pub page_id: u16,
    /// The visible source half, independent of screen position.
    pub half: Half,
    /// Clockwise angle in degrees, rounded to the nearest degree in 0..360.
    pub rotation: u16,
    /// Whether the image was reflected horizontally before the reported rotation.
    pub mirrored: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y
    }

    fn cross(self, rhs: Self) -> f64 {
        self.x * rhs.y - self.y * rhs.x
    }

    fn screen_order(self, rhs: Self) -> Ordering {
        self.x
            .total_cmp(&rhs.x)
            .then_with(|| self.y.total_cmp(&rhs.y))
    }
}

impl Add for Point {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}

impl Sub for Point {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}

impl Mul<f64> for Point {
    type Output = Self;

    fn mul(self, rhs: f64) -> Self {
        Self {
            x: self.x * rhs,
            y: self.y * rhs,
        }
    }
}

impl Div<f64> for Point {
    type Output = Self;

    fn div(self, rhs: f64) -> Self {
        Self {
            x: self.x / rhs,
            y: self.y / rhs,
        }
    }
}

struct Anchors {
    red: Vec<Point>,
    green: Vec<Point>,
    blue: Vec<Point>,
}

fn anchor_color(pixel: &Rgba<u8>) -> u8 {
    let [r, g, b, a] = pixel.0;
    if a < 220 {
        return 0;
    }
    match [r, g, b] {
        [r, g, b] if r >= 210 && g <= 45 && b <= 45 => 1,
        [r, g, b] if g >= 210 && r <= 45 && b <= 45 => 2,
        [r, g, b] if b >= 210 && r <= 45 && g <= 45 => 3,
        _ => 0,
    }
}

fn anchors(image: &RgbaImage) -> Anchors {
    let mut mask: Vec<_> = image.pixels().map(anchor_color).collect();
    let (width, height) = (image.width() as usize, image.height() as usize);
    let mut found = Anchors {
        red: Vec::new(),
        green: Vec::new(),
        blue: Vec::new(),
    };
    let mut queue = Vec::new();
    for start in 0..mask.len() {
        let color = mask[start];
        if color == 0 {
            continue;
        }
        mask[start] = 0;
        queue.push(start);
        let mut sum = Point::default();
        let mut count = 0.0;
        while let Some(pos) = queue.pop() {
            let (x, y) = (pos % width, pos / width);
            sum = sum
                + Point {
                    x: f64::from(u32::try_from(x).unwrap()),
                    y: f64::from(u32::try_from(y).unwrap()),
                };
            count += 1.0;
            for next in [
                (x > 0).then(|| pos - 1),
                (x + 1 < width).then(|| pos + 1),
                (y > 0).then(|| pos - width),
                (y + 1 < height).then(|| pos + width),
            ]
            .into_iter()
            .flatten()
            {
                if mask[next] == color {
                    mask[next] = 0;
                    queue.push(next);
                }
            }
        }
        if count < 9.0 {
            continue;
        }
        let bucket = match color {
            1 => &mut found.red,
            2 => &mut found.green,
            _ => &mut found.blue,
        };
        bucket.push(sum / count);
    }
    found
}

fn read_strip(image: &RgbaImage, red: Point, cell: Point, up: Point) -> VisiblePage {
    let mut bits = 0u16;
    for i in 1..=11 {
        let point = red + cell * f64::from(i);
        // These samples lie on the segment between the in-bounds anchor centres.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let [r, g, b, _] = image
            .get_pixel(point.x.round() as u32, point.y.round() as u32)
            .0;
        let black = u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114 < 128_000;
        bits = (bits << 1) | u16::from(black);
    }
    let mirrored = cell.cross(up) > 0.0;
    let axis = if mirrored { cell * -1.0 } else { cell };
    let angle = axis.y.atan2(axis.x).to_degrees().round().rem_euclid(360.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rotation = angle as u16;
    VisiblePage {
        page_id: bits & 0x3ff,
        half: if bits & 0x400 == 0 {
            Half::Left
        } else {
            Half::Right
        },
        rotation,
        mirrored,
    }
}

fn decode(image: &RgbaImage) -> Result<Vec<VisiblePage>, Error> {
    let anchors = anchors(image);
    if anchors.red.is_empty() {
        return Err(Error::Shot("no red strip anchor".to_owned()));
    }
    let mut pages = BTreeMap::<u16, (Point, VisiblePage)>::new();
    for red in anchors.red {
        let mut strips = anchors.blue.iter().flat_map(|&blue| {
            let cell = (blue - red) / 12.0;
            let size = cell.length();
            anchors.green.iter().filter_map(move |&green| {
                let up = green - red;
                ((up.length() - size).abs() <= size * 0.25
                    && cell.dot(up).abs() <= size * size * 0.22)
                    .then_some((cell, up))
            })
        });
        let Some((cell, up)) = strips.next() else {
            return Err(Error::Shot(
                "red anchor has no matching green and blue anchors".to_owned(),
            ));
        };
        if strips.next().is_some() {
            return Err(Error::Shot(
                "red anchor has multiple matching strips".to_owned(),
            ));
        }
        let page = read_strip(image, red, cell, up);
        let center = red + cell * 6.0;
        match pages.entry(page.page_id) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert((center, page));
            }
            std::collections::btree_map::Entry::Occupied(mut slot) => {
                let (prior_center, prior) = slot.get_mut();
                if prior.half == Half::Whole
                    || prior.half == page.half
                    || prior
                        .rotation
                        .abs_diff(page.rotation)
                        .min(360 - prior.rotation.abs_diff(page.rotation))
                        > 2
                    || prior.mirrored != page.mirrored
                {
                    return Err(Error::Shot(format!(
                        "conflicting strips for page {}",
                        page.page_id
                    )));
                }
                *prior_center = (*prior_center + center) / 2.0;
                prior.half = Half::Whole;
            }
        }
    }
    let mut ordered: Vec<_> = pages.into_values().collect();
    ordered.sort_by(|a, b| a.0.screen_order(b.0));
    Ok(ordered.into_iter().map(|(_, page)| page).collect())
}

/// Read the visible pages in a PNG, in physical left-to-right order (then top-to-bottom).
///
/// # Errors
///
/// Returns an error for invalid PNG data or absent, ambiguous or conflicting strips.
pub fn decode_png(bytes: &[u8]) -> Result<Vec<VisiblePage>, Error> {
    let image = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png).decode()?;
    decode(&image.into_rgba8())
}
