//! Display geometry without FFmpeg: the display matrix normalised to quarter
//! turns, square pixels, and turning a BGRA picture so frames and posters
//! arrive the way the picture is meant to be seen.

use lt_format_api::stream::Orientation;

/// The orientation a container's 3×3 display matrix asks for.
///
/// The matrix maps a coded pixel `[u v 1]` to the display, with its upper
/// left 2×2 block holding the rotation and mirror in 16.16 fixed point. A
/// negative determinant means a mirror, which is taken out first; the rest
/// is a clockwise turn, rounded to the nearest quarter. A singular matrix is
/// ignored.
#[must_use]
pub fn from_display_matrix(matrix: &[i32; 9]) -> Orientation {
    let [a, b, _, c, d, ..] = matrix.map(f64::from);
    let determinant = a * d - b * c;
    if determinant == 0.0 {
        return Orientation::UPRIGHT;
    }
    let mirrored = determinant < 0.0;
    // Without the mirror (x -> -x applied first), the block is a pure turn
    // whose first row is (cos, sin) of the clockwise angle.
    let (cos, sin) = if mirrored { (-a, -b) } else { (a, b) };
    let degrees = sin.atan2(cos).to_degrees();
    let quarters = (degrees / 90.0).round().rem_euclid(4.0);
    Orientation {
        // The value is a whole number in 0..4 after rem_euclid.
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        quarter_turns: quarters as u8 % 4,
        mirrored,
    }
}

/// The square-pixel size of a coded picture: the width stretched by the
/// sample aspect ratio, the height kept. A missing or degenerate ratio means
/// square pixels.
#[must_use]
pub fn square_size(width: u32, height: u32, sample_aspect: (i32, i32)) -> (u32, u32) {
    let (num, den) = sample_aspect;
    if num <= 0 || den <= 0 || num == den || width == 0 {
        return (width, height);
    }
    let stretched = (u64::from(width) * num.unsigned_abs() as u64 + den.unsigned_abs() as u64 / 2)
        / den.unsigned_abs() as u64;
    (u32::try_from(stretched).unwrap_or(u32::MAX).max(1), height)
}

/// The reduced sample aspect ratio, `(1, 1)` when unknown.
#[must_use]
pub fn reduced_aspect(sample_aspect: (i32, i32)) -> (u32, u32) {
    let (num, den) = sample_aspect;
    if num <= 0 || den <= 0 {
        return (1, 1);
    }
    let (mut x, mut y) = (num.unsigned_abs(), den.unsigned_abs());
    while y != 0 {
        (x, y) = (y, x % y);
    }
    (num.unsigned_abs() / x, den.unsigned_abs() / x)
}

/// Copies a BGRA picture of `width` by `height` from `src` (rows `src_stride`
/// bytes apart) into `dst` turned and mirrored by `orientation`; `dst` rows
/// are `dst_stride` bytes apart and hold the display size.
///
/// # Panics
///
/// When either buffer is too small for its picture; callers size both.
pub fn turn_bgra(
    src: &[u8],
    src_stride: usize,
    width: u32,
    height: u32,
    orientation: Orientation,
    dst: &mut [u8],
    dst_stride: usize,
) {
    let (w, h) = (width as usize, height as usize);
    let (out_w, out_h) = orientation.display_size(width, height);
    let (out_w, out_h) = (out_w as usize, out_h as usize);
    assert!(src_stride >= w * 4 && src.len() >= src_stride * h.saturating_sub(1) + w * 4);
    assert!(
        dst_stride >= out_w * 4 && dst.len() >= dst_stride * out_h.saturating_sub(1) + out_w * 4
    );
    let pixel = |x: usize, y: usize| -> [u8; 4] {
        let at = y * src_stride + x * 4;
        [src[at], src[at + 1], src[at + 2], src[at + 3]]
    };
    for out_y in 0..out_h {
        let row = &mut dst[out_y * dst_stride..out_y * dst_stride + out_w * 4];
        for (out_x, target) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            // Undo the turn, then the mirror: where in the coded picture the
            // displayed pixel comes from.
            let (x, y) = match orientation.quarter_turns % 4 {
                0 => (out_x, out_y),
                1 => (out_y, h - 1 - out_x),
                2 => (w - 1 - out_x, h - 1 - out_y),
                _ => (w - 1 - out_y, out_x),
            };
            let x = if orientation.mirrored { w - 1 - x } else { x };
            *target = pixel(x, y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: i32 = 1 << 16;

    fn matrix(a: i32, b: i32, c: i32, d: i32) -> [i32; 9] {
        [a, b, 0, c, d, 0, 0, 0, 1 << 30]
    }

    fn turned(quarter_turns: u8, mirrored: bool) -> Orientation {
        Orientation {
            quarter_turns,
            mirrored,
        }
    }

    #[test]
    fn display_matrices_normalise_to_quarter_turns_and_mirrors() {
        assert_eq!(
            from_display_matrix(&matrix(ONE, 0, 0, ONE)),
            Orientation::UPRIGHT
        );
        // Maps right to down with y pointing down: a clockwise quarter turn,
        // for which FFmpeg's own autorotate inserts `transpose=clock`.
        assert_eq!(
            from_display_matrix(&matrix(0, ONE, -ONE, 0)),
            turned(1, false)
        );
        assert_eq!(
            from_display_matrix(&matrix(-ONE, 0, 0, -ONE)),
            turned(2, false)
        );
        assert_eq!(
            from_display_matrix(&matrix(0, -ONE, ONE, 0)),
            turned(3, false)
        );
        assert_eq!(
            from_display_matrix(&matrix(-ONE, 0, 0, ONE)),
            turned(0, true)
        );
        assert_eq!(
            from_display_matrix(&matrix(ONE, 0, 0, -ONE)),
            turned(2, true)
        );
        assert_eq!(
            from_display_matrix(&matrix(0, ONE, ONE, 0)),
            turned(3, true)
        );
        assert_eq!(
            from_display_matrix(&matrix(0, -ONE, -ONE, 0)),
            turned(1, true)
        );
        assert_eq!(
            from_display_matrix(&matrix(0, 0, 0, 0)),
            Orientation::UPRIGHT
        );
        // A turn a little off a quarter rounds to it.
        let near = matrix(1_000, ONE, -ONE, 1_000);
        assert_eq!(from_display_matrix(&near), turned(1, false));
    }

    #[test]
    fn anamorphic_pictures_widen_to_square_pixels() {
        assert_eq!(square_size(720, 480, (32, 27)), (853, 480));
        assert_eq!(square_size(1440, 1080, (4, 3)), (1920, 1080));
        assert_eq!(square_size(640, 360, (1, 1)), (640, 360));
        assert_eq!(square_size(640, 360, (0, 1)), (640, 360));
        assert_eq!(square_size(640, 360, (1, 0)), (640, 360));
        assert_eq!(square_size(0, 360, (2, 1)), (0, 360));
        assert_eq!(square_size(1, 1, (1, 1_000_000)), (1, 1));
        assert_eq!(reduced_aspect((64, 54)), (32, 27));
        assert_eq!(reduced_aspect((0, 1)), (1, 1));
        assert_eq!(reduced_aspect((5, 5)), (1, 1));
    }

    /// A 3×2 picture whose pixels are numbered 0..6 in reading order.
    fn numbered() -> Vec<u8> {
        (0..6_u8).flat_map(|n| [n, n, n, 255]).collect()
    }

    fn turn(orientation: Orientation) -> (u32, u32, Vec<u8>) {
        let (w, h) = orientation.display_size(3, 2);
        let stride = w as usize * 4 + 8;
        let mut out = vec![9_u8; stride * h as usize];
        turn_bgra(&numbered(), 12, 3, 2, orientation, &mut out, stride);
        let order = out
            .chunks(stride)
            .flat_map(|row| row[..w as usize * 4].chunks(4).map(|px| px[0]))
            .collect();
        assert!(
            out.chunks(stride)
                .all(|row| row[w as usize * 4..] == [9; 8])
        );
        (w, h, order)
    }

    #[test]
    fn pictures_turn_clockwise_after_their_mirror() {
        // 0 1 2
        // 3 4 5
        assert_eq!(turn(Orientation::UPRIGHT), (3, 2, vec![0, 1, 2, 3, 4, 5]));
        assert_eq!(turn(turned(1, false)), (2, 3, vec![3, 0, 4, 1, 5, 2]));
        assert_eq!(turn(turned(2, false)), (3, 2, vec![5, 4, 3, 2, 1, 0]));
        assert_eq!(turn(turned(3, false)), (2, 3, vec![2, 5, 1, 4, 0, 3]));
        assert_eq!(turn(turned(0, true)), (3, 2, vec![2, 1, 0, 5, 4, 3]));
        assert_eq!(turn(turned(1, true)), (2, 3, vec![5, 2, 4, 1, 3, 0]));
        assert_eq!(turn(turned(2, true)), (3, 2, vec![3, 4, 5, 0, 1, 2]));
        assert_eq!(turn(turned(3, true)), (2, 3, vec![0, 3, 1, 4, 2, 5]));
    }
}
