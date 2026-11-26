//! Structured colour diagnostics surfaced in the reader's file info panel.

use lt_format_api::{AlphaMode, Cicp, ColorModel};

/// Presentation surface colour contract.
///
/// On compositor-managed SDR surfaces (1.0 default), the pipeline emits sRGB
/// once so the OS compositor performs any display-profile adaptation without
/// double-converting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PresentationSurface {
    /// Compositor-managed SDR sRGB surface: emit sRGB once, no monitor LUT.
    #[default]
    CompositorManagedSrgb,
    /// Linear sRGB working output (for diagnostics, testing, or linear targets).
    LinearSrgb,
}

impl PresentationSurface {
    /// Human-readable description of the presentation surface contract.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CompositorManagedSrgb => "Compositor-managed SDR sRGB (single encode)",
            Self::LinearSrgb => "Linear sRGB",
        }
    }
}

/// What colour tags the source container carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceTagKind {
    /// No embedded ICC profile or CICP tag.
    Untagged,
    /// Embedded ICC profile only.
    Icc,
    /// Embedded CICP / NCLX code points only.
    Cicp,
    /// Both an embedded ICC profile and CICP / NCLX code points.
    IccAndCicp,
}

impl SourceTagKind {
    /// Human-readable label for file info display.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Untagged => "Untagged",
            Self::Icc => "ICC profile",
            Self::Cicp => "CICP",
            Self::IccAndCicp => "ICC + CICP",
        }
    }
}

/// Which tag won when ICC and CICP disagreed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConflictResolution {
    /// CICP took precedence (PNG 3rd Ed. / ISO 23091-2 RGB policy).
    Cicp,
    /// The embedded ICC profile took precedence.
    Icc,
    /// Both were unusable; the untagged fallback applied.
    Fallback,
}

impl ConflictResolution {
    /// Human-readable name of the chosen authority.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cicp => "CICP",
            Self::Icc => "ICC profile",
            Self::Fallback => "Fallback",
        }
    }
}

/// Recoverable colour-management warnings and fallback events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorWarning {
    /// CMYK source had no usable CMYK ICC profile; converted via subtractive fallback.
    UntaggedCmykFallback,
    /// Embedded ICC and CICP tags describe materially different colour spaces.
    ConflictingIccAndCicp {
        /// Summary of the embedded ICC profile.
        icc_summary: String,
        /// Summary of the embedded CICP tag.
        cicp_summary: String,
        /// Which tag governed the active transform.
        chosen: ConflictResolution,
    },
    /// Embedded ICC profile failed validation or parsing and was ignored.
    CorruptIccProfile {
        /// Parser rejection detail.
        reason: String,
    },
    /// Embedded ICC profile exceeded the bounded byte cap and was dropped.
    OversizedIccProfile {
        /// Observed byte count when available.
        bytes: Option<usize>,
        /// Maximum allowed byte count.
        max_bytes: usize,
    },
    /// Embedded ICC profile colour space did not match the decoded pixels.
    IncompatibleIccColorSpace {
        /// Colour space declared by the ICC header.
        profile_space: String,
        /// Colour model decoded from the source.
        source_model: ColorModel,
    },
    /// Embedded CICP tag used unspecified or unsupported code points.
    UnsupportedCicp {
        /// The raw CICP tag.
        cicp: Cicp,
        /// Why the tag could not be applied.
        reason: String,
    },
    /// HDR transfer (PQ/HLG) was mapped into SDR sRGB for 1.0 presentation.
    HdrToneMappedToSdr {
        /// Raw CICP transfer code point (e.g. 16 = PQ, 18 = HLG).
        transfer: u8,
    },
}

impl ColorWarning {
    /// Concise user-facing diagnostic line for the file info panel.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::UntaggedCmykFallback => {
                "Untagged CMYK source: applied fallback CMYK→sRGB conversion".into()
            }
            Self::ConflictingIccAndCicp {
                icc_summary,
                cicp_summary,
                chosen,
            } => format!(
                "Conflicting ICC ({icc_summary}) and CICP ({cicp_summary}): using {}",
                chosen.label()
            ),
            Self::CorruptIccProfile { reason } => {
                format!("Corrupt ICC profile ignored ({reason}); using fallback")
            }
            Self::OversizedIccProfile { bytes, max_bytes } => match bytes {
                Some(size) => format!(
                    "ICC profile ({size} bytes) exceeded {max_bytes}-byte cap and was ignored"
                ),
                None => format!("ICC profile exceeded {max_bytes}-byte cap and was ignored"),
            },
            Self::IncompatibleIccColorSpace {
                profile_space,
                source_model,
            } => format!(
                "ICC profile colour space ({profile_space}) does not match {} source; ignored",
                color_model_label(*source_model)
            ),
            Self::UnsupportedCicp { cicp, reason } => format!(
                "Unsupported CICP ({}) ignored ({reason})",
                cicp_label(*cicp)
            ),
            Self::HdrToneMappedToSdr { transfer } => format!(
                "HDR transfer ({}) tone-mapped to SDR sRGB",
                cicp_transfer_name(*transfer)
            ),
        }
    }
}

/// Complete colour-management diagnostics for one decoded page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorDiagnostics {
    /// Decoded source colour model.
    pub source_model: ColorModel,
    /// Native bits per channel reported by the decoder (0 when unknown).
    pub bit_depth: u8,
    /// Alpha interpretation reported by the decoder.
    pub alpha_mode: AlphaMode,
    /// Which colour tags the source carried.
    pub source_tag: SourceTagKind,
    /// Profile description string (`desc` tag), when an ICC profile was parsed.
    pub icc_description: Option<String>,
    /// Embedded ICC profile byte length, when present.
    pub icc_bytes: Option<usize>,
    /// Embedded CICP / NCLX tag, when present.
    pub cicp: Option<Cicp>,
    /// Summary of the active colour pipeline applied to pixels.
    pub active_transform: String,
    /// Target presentation surface contract.
    pub presentation_surface: PresentationSurface,
    /// Non-fatal fallback, conflict, or hostile-input warnings.
    pub warnings: Vec<ColorWarning>,
}

impl ColorDiagnostics {
    /// Whether any fallback, conflict, or validation warning was recorded.
    #[must_use]
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    /// Key-value rows suitable for displaying in the file info panel.
    #[must_use]
    pub fn summary_rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = Vec::with_capacity(8);
        let depth = if self.bit_depth == 0 {
            "Unknown".into()
        } else {
            format!("{}-bit", self.bit_depth)
        };
        rows.push((
            "Colour format",
            format!(
                "{} · {depth} · {}",
                color_model_label(self.source_model),
                alpha_mode_label(self.alpha_mode)
            ),
        ));
        rows.push(("Colour tag", self.source_tag.label().into()));
        if let Some(bytes) = self.icc_bytes {
            let desc = self
                .icc_description
                .as_deref()
                .unwrap_or("Unnamed ICC profile");
            rows.push(("ICC profile", format!("{desc} ({bytes} B)")));
        }
        if let Some(cicp) = self.cicp {
            rows.push(("CICP", cicp_label(cicp)));
        }
        rows.push(("Transform", self.active_transform.clone()));
        rows.push(("Presentation", self.presentation_surface.label().to_owned()));
        rows
    }
}

/// Human-readable label for a [`ColorModel`].
#[must_use]
pub const fn color_model_label(model: ColorModel) -> &'static str {
    match model {
        ColorModel::Rgb => "RGB",
        ColorModel::Gray => "Grayscale",
        ColorModel::Cmyk => "CMYK",
    }
}

/// Human-readable label for an [`AlphaMode`].
#[must_use]
pub const fn alpha_mode_label(mode: AlphaMode) -> &'static str {
    match mode {
        AlphaMode::Opaque => "Opaque",
        AlphaMode::Straight => "Straight alpha",
        AlphaMode::Premultiplied => "Premultiplied alpha",
    }
}

/// Human-readable label for ITU-T H.273 colour primaries.
#[must_use]
pub const fn cicp_primaries_name(code: u8) -> &'static str {
    match code {
        1 => "BT.709 / sRGB",
        2 => "Unspecified",
        4 => "BT.470M",
        5 => "BT.470BG",
        6 => "BT.601 / SMPTE 170M",
        7 => "SMPTE 240M",
        8 => "Generic Film",
        9 => "BT.2020",
        10 => "XYZ",
        11 => "DCI-P3 (SMPTE 431)",
        12 => "Display P3 (SMPTE 432)",
        22 => "EBU 3213",
        _ => "Unknown",
    }
}

/// Human-readable label for ITU-T H.273 transfer characteristics.
#[must_use]
pub const fn cicp_transfer_name(code: u8) -> &'static str {
    match code {
        1 => "BT.709",
        2 => "Unspecified",
        4 => "Gamma 2.2",
        5 => "Gamma 2.8",
        6 => "BT.601",
        7 => "SMPTE 240M",
        8 => "Linear",
        13 => "sRGB",
        14 => "BT.2020 10-bit",
        15 => "BT.2020 12-bit",
        16 => "PQ (ST 2084)",
        18 => "HLG",
        _ => "Unknown",
    }
}

/// Human-readable label for ITU-T H.273 matrix coefficients.
#[must_use]
pub const fn cicp_matrix_name(code: u8) -> &'static str {
    match code {
        0 => "Identity",
        1 => "BT.709",
        2 => "Unspecified",
        4 => "FCC",
        5 => "BT.470BG",
        6 => "SMPTE 170M",
        8 => "YCgCo",
        9 => "BT.2020 NCL",
        10 => "BT.2020 CL",
        _ => "Other",
    }
}

/// Formats a [`Cicp`] tag into a readable summary string.
#[must_use]
pub fn cicp_label(cicp: Cicp) -> String {
    let range = if cicp.full_range { "Full" } else { "Narrow" };
    format!(
        "{} / {} / {} ({range}) [{}/{}/{}]",
        cicp_primaries_name(cicp.primaries),
        cicp_transfer_name(cicp.transfer),
        cicp_matrix_name(cicp.matrix),
        cicp.primaries,
        cicp.transfer,
        cicp.matrix
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_warnings_format_all_variants_and_cicp_tables() {
        assert!(
            PresentationSurface::CompositorManagedSrgb
                .label()
                .contains("SDR sRGB")
        );
        assert_eq!(PresentationSurface::LinearSrgb.label(), "Linear sRGB");

        assert_eq!(SourceTagKind::Untagged.label(), "Untagged");
        assert_eq!(SourceTagKind::Icc.label(), "ICC profile");
        assert_eq!(SourceTagKind::Cicp.label(), "CICP");
        assert_eq!(SourceTagKind::IccAndCicp.label(), "ICC + CICP");

        assert_eq!(ConflictResolution::Cicp.label(), "CICP");
        assert_eq!(ConflictResolution::Icc.label(), "ICC profile");
        assert_eq!(ConflictResolution::Fallback.label(), "Fallback");

        assert_eq!(color_model_label(ColorModel::Rgb), "RGB");
        assert_eq!(color_model_label(ColorModel::Gray), "Grayscale");
        assert_eq!(color_model_label(ColorModel::Cmyk), "CMYK");

        assert_eq!(alpha_mode_label(AlphaMode::Opaque), "Opaque");
        assert_eq!(alpha_mode_label(AlphaMode::Straight), "Straight alpha");
        assert_eq!(
            alpha_mode_label(AlphaMode::Premultiplied),
            "Premultiplied alpha"
        );

        let warnings = [
            ColorWarning::UntaggedCmykFallback,
            ColorWarning::ConflictingIccAndCicp {
                icc_summary: "sRGB".into(),
                cicp_summary: "Display P3".into(),
                chosen: ConflictResolution::Cicp,
            },
            ColorWarning::CorruptIccProfile {
                reason: "bad tag".into(),
            },
            ColorWarning::OversizedIccProfile {
                bytes: Some(3_000_000),
                max_bytes: 2_097_152,
            },
            ColorWarning::OversizedIccProfile {
                bytes: None,
                max_bytes: 1_048_576,
            },
            ColorWarning::IncompatibleIccColorSpace {
                profile_space: "Gray".into(),
                source_model: ColorModel::Rgb,
            },
            ColorWarning::UnsupportedCicp {
                cicp: Cicp {
                    primaries: 2,
                    transfer: 2,
                    matrix: 2,
                    full_range: false,
                },
                reason: "unspecified".into(),
            },
            ColorWarning::HdrToneMappedToSdr { transfer: 16 },
        ];
        for warning in &warnings {
            assert!(!warning.message().is_empty());
        }
        assert!(warnings[3].message().contains("3000000"));
        assert!(warnings[4].message().contains("1048576"));
        assert!(warnings[7].message().contains("PQ"));

        for (code, expected) in [
            (1, "BT.709"),
            (2, "Unspecified"),
            (4, "BT.470M"),
            (5, "BT.470BG"),
            (6, "BT.601"),
            (7, "SMPTE 240M"),
            (8, "Generic Film"),
            (9, "BT.2020"),
            (10, "XYZ"),
            (11, "DCI-P3"),
            (12, "Display P3"),
            (22, "EBU 3213"),
            (99, "Unknown"),
        ] {
            assert!(cicp_primaries_name(code).contains(expected), "{code}");
        }
        for (code, expected) in [
            (1, "BT.709"),
            (2, "Unspecified"),
            (4, "Gamma 2.2"),
            (5, "Gamma 2.8"),
            (6, "BT.601"),
            (7, "SMPTE 240M"),
            (8, "Linear"),
            (13, "sRGB"),
            (14, "BT.2020 10-bit"),
            (15, "BT.2020 12-bit"),
            (16, "PQ"),
            (18, "HLG"),
            (99, "Unknown"),
        ] {
            assert!(cicp_transfer_name(code).contains(expected), "{code}");
        }
        for (code, expected) in [
            (0, "Identity"),
            (1, "BT.709"),
            (2, "Unspecified"),
            (4, "FCC"),
            (5, "BT.470BG"),
            (6, "SMPTE 170M"),
            (8, "YCgCo"),
            (9, "BT.2020 NCL"),
            (10, "BT.2020 CL"),
            (99, "Other"),
        ] {
            assert!(cicp_matrix_name(code).contains(expected), "{code}");
        }

        let narrow_label = cicp_label(Cicp {
            primaries: 9,
            transfer: 16,
            matrix: 9,
            full_range: false,
        });
        assert!(narrow_label.contains("Narrow") && narrow_label.contains("BT.2020"));

        let diag = ColorDiagnostics {
            source_model: ColorModel::Gray,
            bit_depth: 0,
            alpha_mode: AlphaMode::Premultiplied,
            source_tag: SourceTagKind::Icc,
            icc_description: None,
            icc_bytes: Some(512),
            cicp: None,
            active_transform: "Gray".into(),
            presentation_surface: PresentationSurface::LinearSrgb,
            warnings: Vec::new(),
        };
        let rows = diag.summary_rows();
        assert!(
            rows.iter()
                .any(|(k, v)| *k == "Colour format" && v.contains("Unknown"))
        );
        assert!(
            rows.iter()
                .any(|(k, v)| *k == "ICC profile" && v.contains("Unnamed"))
        );
    }
}
