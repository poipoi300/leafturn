//! Mouse gestures and tap zones, as NeeView spells them.
//!
//! A mouse gesture is a run of strokes drawn with a button held, NeeView's
//! `MouseSequence`: stored as the letters `U`, `D`, `L` and `R`, with `C` for
//! a click inside the gesture, and shown as arrows. A tap zone is one of the
//! five touch areas of NeeView's `TouchArea`. This module names them, so the
//! keymap, the binding inspector and a recogniser agree on one value and one
//! spelling, and [`GestureBuilder`] turns pointer movement into strokes as
//! NeeView does. When a gesture starts and ends is up to whoever feeds it.

use std::{cmp::Ordering, fmt, str::FromStr};

use lt_command::CommandId;

use crate::{mouse::Point, tap_grid::TapZoneGrid};

/// One stroke of a mouse gesture: NeeView's `MouseDirection`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stroke {
    /// A stroke up.
    Up,
    /// A stroke down.
    Down,
    /// A stroke to the left.
    Left,
    /// A stroke to the right.
    Right,
    /// A click of another button inside the gesture.
    Click,
}

impl Stroke {
    /// The letter NeeView stores.
    #[must_use]
    pub const fn letter(self) -> char {
        match self {
            Self::Up => 'U',
            Self::Down => 'D',
            Self::Left => 'L',
            Self::Right => 'R',
            Self::Click => 'C',
        }
    }

    /// What NeeView shows: an arrow, or the word for a click.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Up => "↑",
            Self::Down => "↓",
            Self::Left => "←",
            Self::Right => "→",
            Self::Click => "Click",
        }
    }

    fn parse(letter: char) -> Option<Self> {
        Some(match letter.to_ascii_uppercase() {
            'U' => Self::Up,
            'D' => Self::Down,
            'L' => Self::Left,
            'R' => Self::Right,
            'C' => Self::Click,
            _ => return None,
        })
    }
}

/// The most strokes a gesture holds.
pub const MAX_STROKES: usize = 16;

/// One to [`MAX_STROKES`] strokes, first drawn first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Gesture {
    strokes: [Stroke; MAX_STROKES],
    len: u8,
}

/// Why text is not a mouse gesture, or why a gesture cannot be drawn.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GestureError {
    /// No stroke at all.
    #[error("a mouse gesture needs a stroke: U, D, L, R or C")]
    Empty,
    /// A letter that is not a stroke.
    #[error("{0:?} is not a stroke; use U, D, L, R or C")]
    Stroke(char),
    /// More strokes than [`MAX_STROKES`].
    #[error("a mouse gesture holds at most {MAX_STROKES} strokes")]
    TooLong,
    /// The same directional stroke twice in a row, which pointer motion merges
    /// into one stroke.
    #[error("a mouse gesture cannot repeat {0} twice in a row")]
    RepeatedStroke(char),
    /// A click stroke without a directional stroke before it.
    #[error("a mouse gesture cannot start with C; draw a direction first")]
    LeadingClick,
    /// A stroke after `C`, which submits the gesture as soon as it is clicked.
    #[error("a mouse gesture ends on C and cannot continue after it")]
    StrokeAfterClick,
}

impl Gesture {
    /// The gesture of `strokes`.
    ///
    /// # Errors
    ///
    /// Refuses no strokes and more than [`MAX_STROKES`].
    pub fn new(strokes: &[Stroke]) -> Result<Self, GestureError> {
        if strokes.is_empty() {
            return Err(GestureError::Empty);
        }
        if strokes.len() > MAX_STROKES {
            return Err(GestureError::TooLong);
        }
        let mut array = [Stroke::Up; MAX_STROKES];
        array[..strokes.len()].copy_from_slice(strokes);
        Ok(Self {
            strokes: array,
            len: u8::try_from(strokes.len()).expect("at most sixteen strokes"),
        })
    }

    /// Checks that a binding can actually be drawn in the reader: it starts
    /// with a directional stroke, never repeats the same stroke twice in a
    /// row, and uses `C` at most once, as the final stroke.
    ///
    /// # Errors
    ///
    /// Says why the gesture cannot be drawn.
    pub fn bindable(self) -> Result<Self, GestureError> {
        let strokes = self.strokes();
        if strokes.first() == Some(&Stroke::Click) {
            return Err(GestureError::LeadingClick);
        }
        if strokes[..strokes.len().saturating_sub(1)].contains(&Stroke::Click) {
            return Err(GestureError::StrokeAfterClick);
        }
        if let Some(pair) = strokes.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(GestureError::RepeatedStroke(pair[0].letter()));
        }
        Ok(self)
    }

    /// Whether pointer movement and a secondary-button click can draw this
    /// gesture in the reader.
    #[must_use]
    pub fn is_drawable(&self) -> bool {
        self.bindable().is_ok()
    }

    /// The strokes, first drawn first.
    pub fn strokes(&self) -> &[Stroke] {
        &self.strokes[..usize::from(self.len)]
    }

    /// The gesture as NeeView shows it: `↑↓`.
    #[must_use]
    pub fn symbols(&self) -> String {
        self.strokes()
            .iter()
            .map(|stroke| stroke.symbol())
            .collect()
    }
}

impl Ord for Gesture {
    fn cmp(&self, other: &Self) -> Ordering {
        self.strokes().cmp(other.strokes())
    }
}

impl PartialOrd for Gesture {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl FromStr for Gesture {
    type Err = GestureError;

    /// NeeView's stored letters, in any case, such as `UD`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let strokes = text
            .trim()
            .chars()
            .map(|letter| Stroke::parse(letter).ok_or(GestureError::Stroke(letter)))
            .collect::<Result<Vec<Stroke>, GestureError>>()?;
        Self::new(&strokes)
    }
}

impl fmt::Display for Gesture {
    /// NeeView's stored letters: `UD`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.strokes()
            .iter()
            .try_for_each(|stroke| write!(f, "{}", stroke.letter()))
    }
}

/// NeeView's `Mouse.GestureMinimumDistance`, in pixels: how far the pointer
/// moves on either axis before the move counts.
pub const MINIMUM_GESTURE_DISTANCE: f64 = 30.0;

/// The four stroke directions and their unit vectors, y growing downwards.
const DIRECTIONS: [(Stroke, (f64, f64)); 4] = [
    (Stroke::Up, (0.0, -1.0)),
    (Stroke::Right, (1.0, 0.0)),
    (Stroke::Down, (0.0, 1.0)),
    (Stroke::Left, (-1.0, 0.0)),
];

/// Strokes recognised from pointer movement, as NeeView's
/// `MouseSequenceBuilder` recognises them.
///
/// A move counts once it reaches the minimum distance on either axis from
/// where the last counted move ended. A move within 60° of the stroke being
/// drawn continues it. Otherwise a move within 30° of an axis starts a
/// stroke that way, and a diagonal move adds nothing. A click counts once a
/// stroke has been drawn.
#[derive(Clone, Debug)]
pub struct GestureBuilder {
    minimum: f64,
    strokes: Vec<Stroke>,
    /// The unit vector of the stroke being drawn.
    direction: Option<(f64, f64)>,
    origin: Point,
}

impl GestureBuilder {
    /// A gesture starting at `at` that counts moves of `minimum` pixels.
    #[must_use]
    pub const fn new(minimum: f64, at: Point) -> Self {
        Self {
            minimum,
            strokes: Vec::new(),
            direction: None,
            origin: at,
        }
    }

    /// The pointer moved to `at`.
    pub fn moved(&mut self, at: Point) {
        if self.strokes.len() == MAX_STROKES {
            return;
        }
        let step = (at.x - self.origin.x, at.y - self.origin.y);
        if step.0.abs() < self.minimum && step.1.abs() < self.minimum {
            return;
        }
        let continues = self
            .direction
            .is_some_and(|direction| angle(direction, step) < 60.0);
        if !continues
            && let Some((stroke, direction)) = DIRECTIONS
                .into_iter()
                .find(|&(_, direction)| angle(direction, step) < 30.0)
        {
            self.direction = Some(direction);
            self.strokes.push(stroke);
        }
        self.origin = at;
    }

    /// The left button was pressed inside the gesture.
    pub fn click(&mut self) {
        if !self.is_empty() && self.strokes.len() < MAX_STROKES {
            self.strokes.push(Stroke::Click);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.strokes.is_empty()
    }

    /// The strokes drawn so far, first drawn first.
    #[must_use]
    pub fn strokes(&self) -> &[Stroke] {
        &self.strokes
    }

    /// The gesture drawn so far, if a stroke was. Strokes past
    /// [`MAX_STROKES`] are not part of it.
    #[must_use]
    pub fn gesture(&self) -> Option<Gesture> {
        Gesture::new(&self.strokes).ok()
    }
}

/// The angle in degrees between a unit vector and a move, either way round.
fn angle((x, y): (f64, f64), (dx, dy): (f64, f64)) -> f64 {
    (x * dy - y * dx).atan2(x * dx + y * dy).to_degrees().abs()
}

/// One stroke that can follow the strokes of a gesture in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureNext {
    /// The stroke.
    pub stroke: Stroke,
    /// The command the gesture runs if it ends with this stroke, after the
    /// reading-order reversal. `None` when only longer gestures go on from it.
    pub command: Option<CommandId>,
    /// How many longer bound gestures go on from it.
    pub longer: usize,
}

/// What a mouse gesture in progress would do, for the live gesture overlay.
///
/// The router builds it from the keymap and the book's reading order alone,
/// so replaying the same events always gives the same states. Nothing here
/// changes the router.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureHudState {
    /// The strokes drawn so far, first drawn first. Empty between the press
    /// and the first stroke.
    pub strokes: Vec<Stroke>,
    /// The command the gesture would run if the button came up now, after the
    /// reading-order reversal.
    pub exact: Option<CommandId>,
    /// The strokes that can follow, in [`Stroke`] order.
    pub next: Vec<GestureNext>,
}

impl GestureHudState {
    /// The strokes as NeeView shows them: `↑↓`.
    #[must_use]
    pub fn symbols(&self) -> String {
        self.strokes.iter().map(|stroke| stroke.symbol()).collect()
    }

    /// The strokes as NeeView stores them: `UD`.
    #[must_use]
    pub fn letters(&self) -> String {
        self.strokes.iter().map(|stroke| stroke.letter()).collect()
    }
}

/// One of NeeView's touch areas (`TouchArea`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TapZone {
    /// The left half, upper half.
    L1,
    /// The left half, lower half.
    L2,
    /// The right half, upper half.
    R1,
    /// The right half, lower half.
    R2,
    /// The middle third of the width, over the upper three quarters.
    Center,
}

/// Why text is not a tap zone.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a tap zone; use TouchL1, TouchL2, TouchR1, TouchR2 or TouchCenter")]
pub struct TapZoneError(pub String);

impl TapZone {
    /// Every zone, in NeeView's order.
    pub const ALL: [Self; 5] = [Self::L1, Self::L2, Self::R1, Self::R2, Self::Center];

    /// NeeView's name for the zone.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::L1 => "TouchL1",
            Self::L2 => "TouchL2",
            Self::R1 => "TouchR1",
            Self::R2 => "TouchR2",
            Self::Center => "TouchCenter",
        }
    }

    /// Where the zone is, in words.
    #[must_use]
    pub const fn place(self) -> &'static str {
        match self {
            Self::L1 => "left side, upper half",
            Self::L2 => "left side, lower half",
            Self::R1 => "right side, upper half",
            Self::R2 => "right side, lower half",
            Self::Center => "middle, above the bottom quarter",
        }
    }

    /// The zone a touch at `x` and `y`, as fractions of the view's width and
    /// height, lands in. The centre zone takes precedence over the quarter it
    /// overlaps, as `TouchAreaExtensions.GetTouchArea` decides. This is
    /// [`TapZoneGrid::neeview`]'s answer.
    #[must_use]
    pub fn at(x: f64, y: f64) -> Self {
        TapZoneGrid::neeview().at(x, y)
    }

    /// The zone on the other side of the screen, in the same row. The centre
    /// has no other side.
    #[must_use]
    pub const fn mirrored(self) -> Self {
        match self {
            Self::L1 => Self::R1,
            Self::L2 => Self::R2,
            Self::R1 => Self::L1,
            Self::R2 => Self::L2,
            Self::Center => Self::Center,
        }
    }
}

impl FromStr for TapZone {
    type Err = TapZoneError;

    /// NeeView's name, in any case: `TouchL1`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        Self::ALL
            .into_iter()
            .find(|zone| zone.name().eq_ignore_ascii_case(text))
            .ok_or_else(|| TapZoneError(text.to_owned()))
    }
}

impl fmt::Display for TapZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gesture(text: &str) -> Gesture {
        text.parse().unwrap()
    }

    #[test]
    fn gestures_use_neeviews_letters_and_show_arrows() {
        assert_eq!(gesture("ud").to_string(), "UD");
        assert_eq!(gesture(" LrC ").to_string(), "LRC");
        assert_eq!(gesture("UD").symbols(), "↑↓");
        assert_eq!(gesture("RLC").symbols(), "→←Click");
        assert_eq!(gesture("U").strokes(), [Stroke::Up]);
        assert_eq!("".parse::<Gesture>(), Err(GestureError::Empty));
        assert_eq!("UX".parse::<Gesture>(), Err(GestureError::Stroke('X')));
        assert_eq!(
            "U".repeat(MAX_STROKES + 1).parse::<Gesture>(),
            Err(GestureError::TooLong)
        );
        assert!("U".repeat(MAX_STROKES).parse::<Gesture>().is_ok());
        for valid in ["U", "D", "L", "R", "UD", "UL", "RL", "UC", "RLC", "UDLRC"] {
            let parsed = gesture(valid);
            assert!(parsed.is_drawable(), "{valid}");
            assert_eq!(parsed.bindable(), Ok(parsed), "{valid}");
        }
        for (invalid, expected) in [
            ("C", GestureError::LeadingClick),
            ("CU", GestureError::LeadingClick),
            ("CC", GestureError::LeadingClick),
            ("UCD", GestureError::StrokeAfterClick),
            ("UCC", GestureError::StrokeAfterClick),
            ("RLCU", GestureError::StrokeAfterClick),
            ("UU", GestureError::RepeatedStroke('U')),
            ("DD", GestureError::RepeatedStroke('D')),
            ("LL", GestureError::RepeatedStroke('L')),
            ("RR", GestureError::RepeatedStroke('R')),
            ("ULRR", GestureError::RepeatedStroke('R')),
        ] {
            let parsed = gesture(invalid);
            assert!(!parsed.is_drawable(), "{invalid}");
            assert_eq!(parsed.bindable(), Err(expected), "{invalid}");
        }
        for error in [
            GestureError::Empty,
            GestureError::Stroke('x'),
            GestureError::TooLong,
            GestureError::RepeatedStroke('U'),
            GestureError::LeadingClick,
            GestureError::StrokeAfterClick,
        ] {
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn gestures_sort_stroke_by_stroke() {
        let mut sorted = [gesture("UD"), gesture("D"), gesture("U"), gesture("UDL")];
        sorted.sort();
        assert_eq!(
            sorted.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["U", "UD", "UDL", "D"]
        );
        assert_eq!(
            gesture("U").partial_cmp(&gesture("D")),
            Some(Ordering::Less)
        );
        // Unused places never make equal gestures differ.
        assert_eq!(Gesture::new(&[Stroke::Down]).unwrap(), gesture("D"));
    }

    fn point(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    /// The gesture drawn through `points` from the origin.
    fn drawn(points: &[(f64, f64)]) -> Option<String> {
        let mut builder = GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, point(0.0, 0.0));
        for &(x, y) in points {
            builder.moved(point(x, y));
        }
        builder.gesture().map(|gesture| gesture.to_string())
    }

    #[test]
    fn strokes_follow_neeviews_mouse_sequence_builder() {
        // Short moves add up from where the last counted move ended.
        assert_eq!(drawn(&[(10.0, 0.0), (29.0, 5.0)]), None);
        assert_eq!(drawn(&[(10.0, 0.0), (30.0, 5.0)]).as_deref(), Some("R"));
        // A stroke drawn on is one stroke, and each turn starts another.
        assert_eq!(
            drawn(&[
                (40.0, 0.0),
                (80.0, 0.0),
                (80.0, 40.0),
                (40.0, 40.0),
                (40.0, 0.0)
            ])
            .as_deref(),
            Some("RDLU")
        );
        // A move up to 60° off the stroke continues it; a diagonal starts
        // nothing.
        assert_eq!(drawn(&[(40.0, 0.0), (80.0, 50.0)]).as_deref(), Some("R"));
        assert_eq!(drawn(&[(40.0, 40.0)]), None);
        assert_eq!(drawn(&[(40.0, 40.0), (40.0, 80.0)]).as_deref(), Some("D"));
        // Going back the way it came is a turn.
        assert_eq!(drawn(&[(0.0, -40.0), (0.0, 0.0)]).as_deref(), Some("UD"));
    }

    #[test]
    fn a_click_counts_inside_a_gesture_and_strokes_stop_at_the_limit() {
        let mut builder = GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, point(0.0, 0.0));
        builder.click();
        assert_eq!(builder.gesture(), None, "a click alone is no gesture");
        builder.moved(point(-40.0, 0.0));
        builder.click();
        assert_eq!(builder.gesture(), Some(gesture("LC")));
        let mut long = GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, point(0.0, 0.0));
        for step in 0..=MAX_STROKES {
            let y = if step % 2 == 0 { 40.0 } else { 0.0 };
            long.moved(point(0.0, y));
        }
        long.click();
        assert_eq!(long.strokes.len(), MAX_STROKES);
        assert_eq!(
            long.gesture().map(|gesture| gesture.strokes().len()),
            Some(MAX_STROKES)
        );
    }

    #[test]
    fn tap_zones_follow_neeviews_areas() {
        assert_eq!(TapZone::at(0.1, 0.1), TapZone::L1);
        assert_eq!(TapZone::at(0.1, 0.9), TapZone::L2);
        assert_eq!(TapZone::at(0.9, 0.1), TapZone::R1);
        assert_eq!(TapZone::at(0.9, 0.9), TapZone::R2);
        // The centre third wins over the quarters it overlaps, except at the
        // bottom.
        assert_eq!(TapZone::at(0.4, 0.2), TapZone::Center);
        assert_eq!(TapZone::at(0.6, 0.7), TapZone::Center);
        assert_eq!(TapZone::at(0.4, 0.8), TapZone::L2);
        assert_eq!(TapZone::at(0.33, 0.2), TapZone::L1, "the edge is outside");
        assert_eq!(TapZone::at(0.5, 0.5), TapZone::Center);
        assert_eq!(TapZone::at(0.7, 0.5), TapZone::R2);
        for zone in TapZone::ALL {
            assert_eq!(zone.name().parse::<TapZone>(), Ok(zone));
            assert_eq!(zone.to_string(), zone.name());
            assert!(!zone.place().is_empty());
        }
        assert_eq!(" touchcenter ".parse::<TapZone>(), Ok(TapZone::Center));
        let error = "TouchL3".parse::<TapZone>().unwrap_err();
        assert_eq!(error, TapZoneError("TouchL3".into()));
        assert!(error.to_string().contains("TouchCenter"));
    }
}
