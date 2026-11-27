//! Camera deltas for a 3D scene page.
//!
//! The registry owns the IDs. Dispatch turns one ID into a delta the scene
//! host sends as a single `Tick`. Holding a direction repeats; reset runs once.

use crate::CommandId;

/// Yaw or pitch step, in millidegrees.
pub const ORBIT_STEP: i32 = 20_000;
/// Pan step, in thousandths of the scene radius.
pub const PAN_STEP: i32 = 400;
/// Zoom step, in thousandths. Positive moves the camera closer.
pub const ZOOM_STEP: i32 = 350;

/// One scene-camera command, as a delta applied to the worker's camera.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneCameraDelta {
    /// Yaw delta, millidegrees.
    pub orbit_yaw: i32,
    /// Pitch delta, millidegrees.
    pub orbit_pitch: i32,
    /// Horizontal pan, thousandths of the scene radius.
    pub pan_x: i32,
    /// Vertical pan, thousandths of the scene radius.
    pub pan_y: i32,
    /// Zoom delta in thousandths.
    pub zoom: i32,
    /// Restore the default framing before the other fields.
    pub reset: bool,
}

impl CommandId {
    /// The camera delta this command applies, when it is a scene-camera command.
    #[must_use]
    pub const fn scene_camera(self) -> Option<SceneCameraDelta> {
        let delta = match self {
            Self::SceneOrbitLeft => SceneCameraDelta {
                orbit_yaw: -ORBIT_STEP,
                ..EMPTY
            },
            Self::SceneOrbitRight => SceneCameraDelta {
                orbit_yaw: ORBIT_STEP,
                ..EMPTY
            },
            Self::SceneOrbitUp => SceneCameraDelta {
                orbit_pitch: ORBIT_STEP,
                ..EMPTY
            },
            Self::SceneOrbitDown => SceneCameraDelta {
                orbit_pitch: -ORBIT_STEP,
                ..EMPTY
            },
            Self::ScenePanLeft => SceneCameraDelta {
                pan_x: -PAN_STEP,
                ..EMPTY
            },
            Self::ScenePanRight => SceneCameraDelta {
                pan_x: PAN_STEP,
                ..EMPTY
            },
            Self::ScenePanUp => SceneCameraDelta {
                pan_y: PAN_STEP,
                ..EMPTY
            },
            Self::ScenePanDown => SceneCameraDelta {
                pan_y: -PAN_STEP,
                ..EMPTY
            },
            Self::SceneZoomIn => SceneCameraDelta {
                zoom: ZOOM_STEP,
                ..EMPTY
            },
            Self::SceneZoomOut => SceneCameraDelta {
                zoom: -ZOOM_STEP,
                ..EMPTY
            },
            Self::SceneCameraReset => SceneCameraDelta {
                reset: true,
                ..EMPTY
            },
            _ => return None,
        };
        Some(delta)
    }
}

const EMPTY: SceneCameraDelta = SceneCameraDelta {
    orbit_yaw: 0,
    orbit_pitch: 0,
    pan_x: 0,
    pan_y: 0,
    zoom: 0,
    reset: false,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_commands_are_the_only_camera_deltas() {
        let expected = [
            (
                CommandId::SceneOrbitLeft,
                SceneCameraDelta {
                    orbit_yaw: -ORBIT_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::SceneOrbitRight,
                SceneCameraDelta {
                    orbit_yaw: ORBIT_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::SceneOrbitUp,
                SceneCameraDelta {
                    orbit_pitch: ORBIT_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::SceneOrbitDown,
                SceneCameraDelta {
                    orbit_pitch: -ORBIT_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::ScenePanLeft,
                SceneCameraDelta {
                    pan_x: -PAN_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::ScenePanRight,
                SceneCameraDelta {
                    pan_x: PAN_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::ScenePanUp,
                SceneCameraDelta {
                    pan_y: PAN_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::ScenePanDown,
                SceneCameraDelta {
                    pan_y: -PAN_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::SceneZoomIn,
                SceneCameraDelta {
                    zoom: ZOOM_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::SceneZoomOut,
                SceneCameraDelta {
                    zoom: -ZOOM_STEP,
                    ..EMPTY
                },
                true,
            ),
            (
                CommandId::SceneCameraReset,
                SceneCameraDelta {
                    reset: true,
                    ..EMPTY
                },
                false,
            ),
        ];
        for (command, delta, repeats) in expected {
            assert_eq!(command.scene_camera(), Some(delta));
            assert_eq!(command.repeats_when_held(), repeats);
        }
        assert!(CommandId::NextPage.scene_camera().is_none());
    }
}
