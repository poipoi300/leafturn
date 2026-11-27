//! Density presets: how large the reader's chrome and its pointer targets are.
//!
//! `Comfortable` keeps the sizes the reader had before presets existed.
//! `Touch` holds every pointer target to 44 × 44 logical pixels, WCAG 2.2's
//! 2.5.5 Target Size (Enhanced). `Compact` tightens the chrome but keeps every
//! target at 2.5.8's 24-pixel minimum.

/// A density preset, persisted as `Look.Density`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Density {
    /// Tighter chrome for large pointer-driven screens.
    Compact,
    /// The reader's standard sizes.
    #[default]
    Comfortable,
    /// Large targets for touch screens and pens.
    Touch,
}

/// The sizes one preset gives the chrome, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DensityMetrics {
    /// The toolbar's height.
    pub toolbar: f32,
    /// The side of a square toolbar button, such as a theme choice or
    /// Settings, including its focus ring.
    pub control: f32,
    /// The height of a toolbar text button, such as Pages.
    pub text_button: f32,
    /// The side of an icon inside a button.
    pub icon: f32,
    /// A page list row.
    pub list_row: f32,
    /// A command palette row.
    pub palette_row: f32,
    /// A recent-books row.
    pub history_row: f32,
    /// The least height of the page slider's pointer target. Zero leaves it
    /// to `Slider.Thickness`.
    pub slider_target: f32,
    /// The smallest pointer target the preset promises.
    pub min_target: f32,
}

impl DensityMetrics {
    /// Every pointer target the metrics size, by name.
    #[must_use]
    pub fn targets(&self) -> [(&'static str, f32); 6] {
        [
            ("control", self.control),
            ("text_button", self.text_button),
            ("list_row", self.list_row),
            ("palette_row", self.palette_row),
            ("history_row", self.history_row),
            ("slider_target", self.slider_target.max(self.min_target)),
        ]
    }
}

impl Density {
    /// Every preset, tightest first.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Comfortable, Self::Touch];

    /// The preset's sizes.
    #[must_use]
    pub const fn metrics(self) -> DensityMetrics {
        match self {
            Self::Compact => DensityMetrics {
                toolbar: 40.0,
                control: 26.0,
                text_button: 28.0,
                icon: 14.0,
                list_row: 26.0,
                palette_row: 30.0,
                history_row: 40.0,
                slider_target: 0.0,
                min_target: 24.0,
            },
            Self::Comfortable => DensityMetrics {
                toolbar: 48.0,
                control: 30.0,
                text_button: 32.0,
                icon: 16.0,
                list_row: 32.0,
                palette_row: 36.0,
                history_row: 48.0,
                slider_target: 0.0,
                min_target: 24.0,
            },
            Self::Touch => DensityMetrics {
                toolbar: 56.0,
                control: 44.0,
                text_button: 44.0,
                icon: 20.0,
                list_row: 44.0,
                palette_row: 44.0,
                history_row: 56.0,
                slider_target: 44.0,
                min_target: 44.0,
            },
        }
    }

    /// The spelling in `settings.toml`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Comfortable => "Comfortable",
            Self::Touch => "Touch",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_keeps_its_promised_target_size() {
        for density in Density::ALL {
            let metrics = density.metrics();
            for (name, size) in metrics.targets() {
                assert!(
                    size >= metrics.min_target,
                    "{density:?} {name} is {size}, below {}",
                    metrics.min_target
                );
            }
            // A toolbar button fits the toolbar with room for its ring.
            assert!(metrics.toolbar >= metrics.control + 4.0, "{density:?}");
            assert!(metrics.toolbar >= metrics.text_button + 4.0, "{density:?}");
            assert!(metrics.icon < metrics.control, "{density:?}");
        }
    }

    #[test]
    fn touch_targets_reach_44_pixels_and_comfortable_keeps_the_old_sizes() {
        let touch = Density::Touch.metrics();
        assert_eq!(touch.min_target, 44.0);
        assert!(touch.targets().iter().all(|(_, size)| *size >= 44.0));
        let comfortable = Density::default().metrics();
        assert_eq!(
            (
                comfortable.toolbar,
                comfortable.control,
                comfortable.text_button,
                comfortable.icon,
                comfortable.list_row,
                comfortable.palette_row,
                comfortable.history_row,
            ),
            (48.0, 30.0, 32.0, 16.0, 32.0, 36.0, 48.0)
        );
        assert_eq!(comfortable.slider_target, 0.0);
        let names: Vec<_> = Density::ALL.iter().map(|d| d.name()).collect();
        assert_eq!(names, ["Compact", "Comfortable", "Touch"]);
    }
}
