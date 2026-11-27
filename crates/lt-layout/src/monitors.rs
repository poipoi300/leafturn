//! Putting a saved window back on the monitors that exist now.
//!
//! A monitor can disappear between runs, a window can end up off every
//! monitor, and Wayland compositors do not let a client choose a position at
//! all. [`restore`] turns a saved [`WindowPlacement`] into something the window
//! system can honour, and says which fallback it took.

use serde::{Deserialize, Serialize};

use crate::geometry::{Point, Rect, Size};

/// The smallest part of a window that must remain on its monitor, so it can
/// still be grabbed.
const MIN_VISIBLE: Size = Size::new(100.0, 50.0);

/// A monitor's stable name, such as a connector name (`DP-1`) or a display
/// UUID. The window system decides what it is; this crate only compares it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MonitorId(String);

/// A monitor identifier was empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a monitor identifier must not be empty")]
pub struct EmptyMonitorId;

impl MonitorId {
    /// Wrap a non-empty name.
    pub fn new(name: impl Into<String>) -> Result<Self, EmptyMonitorId> {
        let name = name.into();
        if name.is_empty() {
            Err(EmptyMonitorId)
        } else {
            Ok(Self(name))
        }
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for MonitorId {
    type Error = EmptyMonitorId;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(name)
    }
}

impl From<MonitorId> for String {
    fn from(id: MonitorId) -> Self {
        id.0
    }
}

/// A connected monitor, in logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// The monitor's name.
    pub id: MonitorId,
    /// Its area in the shared desktop coordinate space.
    pub bounds: Rect,
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// Whether the window system calls this the primary monitor.
    pub primary: bool,
}

/// How a window is shown.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    /// An ordinary window at its saved size.
    #[default]
    Normal,
    /// Maximised on its monitor.
    Maximized,
    /// Filling its monitor with no chrome.
    Fullscreen,
}

impl WindowState {
    /// Every state, in the order a workspace lists them.
    pub const ALL: [Self; 3] = [Self::Normal, Self::Maximized, Self::Fullscreen];

    /// The spelling in layout files and their names.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Maximized => "maximized",
            Self::Fullscreen => "fullscreen",
        }
    }

    /// Whether NeeView 46.3 treats this state as its auto-hide mode by
    /// default: `Window.IsAutoHideInNormal` and `IsAutoHideInMaximized` are
    /// off and `IsAutoHideInFullScreen` is on.
    pub const fn default_auto_hide(self) -> bool {
        matches!(self, Self::Fullscreen)
    }
}

/// Where a window was when the layout was saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowPlacement {
    /// The monitor the window was on.
    pub monitor: MonitorId,
    /// The window's area in desktop coordinates.
    pub bounds: Rect,
    /// Whether it was maximised or fullscreen.
    pub state: WindowState,
}

/// Whether the window system lets a client choose where a window goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementPolicy {
    /// Windows can be placed (X11, macOS, Windows).
    Absolute,
    /// Only the size can be requested (Wayland).
    SizeOnly,
}

/// Why a placement differs from the saved one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// The saved monitor is not connected; the primary monitor is used.
    MonitorMissing(MonitorId),
    /// The window would not have been reachable on its monitor.
    OffScreen,
}

/// A placement the window system can honour.
#[derive(Clone, Debug, PartialEq)]
pub struct RestoredPlacement {
    /// The monitor to open on.
    pub monitor: MonitorId,
    /// The top-left corner, or `None` when the policy leaves it to the
    /// compositor.
    pub origin: Option<Point>,
    /// The size, never larger than the monitor.
    pub size: Size,
    /// How to show the window.
    pub state: WindowState,
    /// Set when the saved placement could not be kept.
    pub fallback: Option<Fallback>,
}

/// Why a placement cannot be restored at all.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    /// No monitor is connected.
    #[error("no monitor is connected")]
    NoMonitors,
    /// A monitor reported an empty or non-finite area.
    #[error("monitor {0:?} reported unusable bounds")]
    InvalidMonitor(String),
    /// The saved window bounds are empty or not finite.
    #[error("the saved window bounds are unusable")]
    InvalidSavedBounds,
}

/// The connected monitor that shows most of a window at `bounds`, for
/// remembering where the window is; `None` when no monitor shows any of it.
/// Monitors showing as much of it as each other go by name.
pub fn monitor_for<'a>(bounds: &Rect, monitors: &'a [Monitor]) -> Option<&'a Monitor> {
    monitors
        .iter()
        .filter_map(|monitor| {
            let shared = bounds.intersection(&monitor.bounds)?;
            Some((shared.size.width * shared.size.height, monitor))
        })
        .max_by(|(area, monitor), (other_area, other)| {
            area.total_cmp(other_area)
                .then_with(|| other.id.cmp(&monitor.id))
        })
        .map(|(_, monitor)| monitor)
}

/// Choose where to open a window saved at `saved`.
pub fn restore(
    saved: &WindowPlacement,
    monitors: &[Monitor],
    policy: PlacementPolicy,
) -> Result<RestoredPlacement, RestoreError> {
    if let Some(bad) = monitors.iter().find(|monitor| !monitor.bounds.is_valid()) {
        return Err(RestoreError::InvalidMonitor(bad.id.as_str().to_owned()));
    }
    if !saved.bounds.is_valid() {
        return Err(RestoreError::InvalidSavedBounds);
    }
    // Backends may list monitors in any order and report no primary, so the
    // fallback must not depend on list order: the top-left monitor wins ties.
    let primary = monitors
        .iter()
        .find(|monitor| monitor.primary)
        .or_else(|| {
            monitors.iter().min_by(|a, b| {
                a.bounds
                    .origin
                    .x
                    .total_cmp(&b.bounds.origin.x)
                    .then(a.bounds.origin.y.total_cmp(&b.bounds.origin.y))
                    .then(a.id.cmp(&b.id))
            })
        })
        .ok_or(RestoreError::NoMonitors)?;
    let (target, mut fallback) = match monitors.iter().find(|monitor| monitor.id == saved.monitor) {
        Some(monitor) => (monitor, None),
        None => (
            primary,
            Some(Fallback::MonitorMissing(saved.monitor.clone())),
        ),
    };
    let size = Size::new(
        saved.bounds.size.width.min(target.bounds.size.width),
        saved.bounds.size.height.min(target.bounds.size.height),
    );
    let origin = match policy {
        PlacementPolicy::SizeOnly => None,
        PlacementPolicy::Absolute => {
            let kept = Rect::new(saved.bounds.origin, size);
            if fallback.is_none() && is_reachable(&kept, &target.bounds) {
                Some(kept.origin)
            } else {
                fallback.get_or_insert(Fallback::OffScreen);
                let center = target.bounds.center();
                Some(Point::new(
                    center.x - size.width / 2.0,
                    center.y - size.height / 2.0,
                ))
            }
        }
    };
    Ok(RestoredPlacement {
        monitor: target.id.clone(),
        origin,
        size,
        state: saved.state,
        fallback,
    })
}

fn is_reachable(window: &Rect, monitor: &Rect) -> bool {
    window.intersection(monitor).is_some_and(|shared| {
        shared.size.width >= MIN_VISIBLE.width.min(window.size.width)
            && shared.size.height >= MIN_VISIBLE.height.min(window.size.height)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> MonitorId {
        MonitorId::new(name).unwrap()
    }

    fn monitor(name: &str, x: f32, primary: bool) -> Monitor {
        Monitor {
            id: id(name),
            bounds: Rect::new(Point::new(x, 0.0), Size::new(1920.0, 1080.0)),
            scale: 1.0,
            primary,
        }
    }

    fn saved(name: &str, x: f32, y: f32, w: f32, h: f32) -> WindowPlacement {
        WindowPlacement {
            monitor: id(name),
            bounds: Rect::new(Point::new(x, y), Size::new(w, h)),
            state: WindowState::Normal,
        }
    }

    fn two_monitors() -> Vec<Monitor> {
        vec![monitor("DP-1", 0.0, true), monitor("DP-2", 1920.0, false)]
    }

    #[test]
    fn a_window_on_a_connected_monitor_keeps_its_place() {
        let placed = restore(
            &saved("DP-2", 2000.0, 100.0, 800.0, 600.0),
            &two_monitors(),
            PlacementPolicy::Absolute,
        )
        .unwrap();
        assert_eq!(placed.monitor, id("DP-2"));
        assert_eq!(placed.origin, Some(Point::new(2000.0, 100.0)));
        assert_eq!(placed.size, Size::new(800.0, 600.0));
        assert_eq!(placed.fallback, None);
    }

    #[test]
    fn a_window_on_a_missing_monitor_is_centred_on_the_primary_one() {
        let monitors = vec![monitor("DP-1", 0.0, true)];
        let placed = restore(
            &saved("DP-2", 2000.0, 100.0, 800.0, 600.0),
            &monitors,
            PlacementPolicy::Absolute,
        )
        .unwrap();
        assert_eq!(placed.monitor, id("DP-1"));
        assert_eq!(placed.origin, Some(Point::new(560.0, 240.0)));
        assert_eq!(placed.fallback, Some(Fallback::MonitorMissing(id("DP-2"))));
    }

    #[test]
    fn without_a_primary_flag_the_top_left_monitor_is_the_fallback_in_any_order() {
        let forward = vec![monitor("A", 0.0, false), monitor("B", 1920.0, false)];
        let backward = vec![monitor("B", 1920.0, false), monitor("A", 0.0, false)];
        for monitors in [forward, backward] {
            let placed = restore(
                &saved("gone", 0.0, 0.0, 100.0, 100.0),
                &monitors,
                PlacementPolicy::Absolute,
            )
            .unwrap();
            assert_eq!(placed.monitor, id("A"));
        }
    }

    #[test]
    fn unusable_saved_bounds_are_an_error() {
        let mut placement = saved("DP-1", 0.0, 0.0, 100.0, 100.0);
        placement.bounds.size.width = f32::NAN;
        let result = restore(&placement, &two_monitors(), PlacementPolicy::Absolute);
        assert_eq!(result, Err(RestoreError::InvalidSavedBounds));
        assert!(
            RestoreError::InvalidSavedBounds
                .to_string()
                .contains("saved")
        );
    }

    #[test]
    fn an_oversized_window_shrinks_to_its_monitor() {
        let placed = restore(
            &saved("DP-1", 0.0, 0.0, 5000.0, 400.0),
            &two_monitors(),
            PlacementPolicy::Absolute,
        )
        .unwrap();
        assert_eq!(placed.size, Size::new(1920.0, 400.0));
    }

    #[test]
    fn a_window_dragged_off_its_monitor_is_pulled_back() {
        let placed = restore(
            &saved("DP-1", 1900.0, 1070.0, 800.0, 600.0),
            &two_monitors(),
            PlacementPolicy::Absolute,
        )
        .unwrap();
        assert_eq!(placed.fallback, Some(Fallback::OffScreen));
        assert_eq!(placed.origin, Some(Point::new(560.0, 240.0)));
    }

    #[test]
    fn a_small_window_flush_with_the_edge_is_still_reachable() {
        let placed = restore(
            &saved("DP-1", 1880.0, 0.0, 40.0, 40.0),
            &two_monitors(),
            PlacementPolicy::Absolute,
        )
        .unwrap();
        assert_eq!(placed.fallback, None);
    }

    #[test]
    fn size_only_policy_never_returns_an_origin() {
        let present = restore(
            &saved("DP-1", 10.0, 10.0, 800.0, 600.0),
            &two_monitors(),
            PlacementPolicy::SizeOnly,
        )
        .unwrap();
        assert_eq!(present.origin, None);
        assert_eq!(present.fallback, None);
        let monitors = vec![monitor("DP-1", 0.0, true)];
        let missing = restore(
            &saved("DP-2", 10.0, 10.0, 800.0, 600.0),
            &monitors,
            PlacementPolicy::SizeOnly,
        )
        .unwrap();
        assert_eq!(missing.origin, None);
        assert_eq!(missing.fallback, Some(Fallback::MonitorMissing(id("DP-2"))));
    }

    #[test]
    fn window_state_survives_the_fallback() {
        let mut placement = saved("DP-2", 0.0, 0.0, 800.0, 600.0);
        placement.state = WindowState::Fullscreen;
        let monitors = vec![monitor("DP-1", 0.0, true)];
        let placed = restore(&placement, &monitors, PlacementPolicy::Absolute).unwrap();
        assert_eq!(placed.state, WindowState::Fullscreen);
    }

    #[test]
    fn no_monitors_is_an_error() {
        let result = restore(
            &saved("DP-1", 0.0, 0.0, 1.0, 1.0),
            &[],
            PlacementPolicy::Absolute,
        );
        assert_eq!(result, Err(RestoreError::NoMonitors));
        assert!(RestoreError::NoMonitors.to_string().contains("no monitor"));
    }

    #[test]
    fn a_monitor_with_unusable_bounds_is_an_error_that_names_it() {
        let mut monitors = two_monitors();
        monitors[1].bounds.size.width = f32::NAN;
        let result = restore(
            &saved("DP-1", 0.0, 0.0, 1.0, 1.0),
            &monitors,
            PlacementPolicy::Absolute,
        );
        assert_eq!(result, Err(RestoreError::InvalidMonitor("DP-2".into())));
    }

    #[test]
    fn window_states_spell_as_in_files_and_only_fullscreen_auto_hides_by_default() {
        let spelled: Vec<_> = WindowState::ALL.map(WindowState::as_str).to_vec();
        assert_eq!(spelled, ["normal", "maximized", "fullscreen"]);
        for state in WindowState::ALL {
            let text = toml::Value::try_from(state).unwrap();
            assert_eq!(text.as_str(), Some(state.as_str()));
            assert_eq!(
                state.default_auto_hide(),
                state == WindowState::Fullscreen,
                "{state:?}"
            );
        }
    }

    #[test]
    fn monitor_ids_must_not_be_empty() {
        assert_eq!(MonitorId::new(""), Err(EmptyMonitorId));
        assert!(EmptyMonitorId.to_string().contains("empty"));
        assert_eq!(MonitorId::new("HEADLESS-2").unwrap().as_str(), "HEADLESS-2");
    }

    #[test]
    fn a_window_belongs_to_the_monitor_that_shows_most_of_it() {
        let monitor = |name: &str, x: f32| Monitor {
            id: MonitorId::new(name).unwrap(),
            bounds: Rect::new(Point::new(x, 0.0), Size::new(1920.0, 1080.0)),
            scale: 1.0,
            primary: x == 0.0,
        };
        let monitors = [monitor("DP-2", 1920.0), monitor("DP-1", 0.0)];
        let at = |x: f32| Rect::new(Point::new(x, 100.0), Size::new(400.0, 300.0));
        let name = |bounds: Rect| monitor_for(&bounds, &monitors).map(|m| m.id.as_str().to_owned());
        assert_eq!(name(at(2_000.0)).as_deref(), Some("DP-2"));
        assert_eq!(name(at(100.0)).as_deref(), Some("DP-1"));
        // Straddling the seam, the larger share wins, and an even split goes
        // by name.
        assert_eq!(name(at(1_800.0)).as_deref(), Some("DP-2"));
        assert_eq!(name(at(1_600.0)).as_deref(), Some("DP-1"));
        assert_eq!(name(at(1_720.0)).as_deref(), Some("DP-1"));
        assert_eq!(name(at(9_000.0)), None);
    }
}
