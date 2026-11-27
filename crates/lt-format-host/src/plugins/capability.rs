//! What a plugin may do (PLAN §6.3): named capabilities beyond the default
//! grant, the media classes it may claim and its memory ceiling.
//!
//! Every plugin gets the default grant: positional reads of the source it is
//! handed, its output sink and rate-limited logging. Everything else is
//! named in the manifest, reviewed by the user and stored with the approval.

use std::collections::BTreeSet;

use lt_format_api::MediaClass;

use super::manifest::PluginKind;

/// A named capability beyond the default grant. `net` is reserved by the
/// RFC and refused, because API 1.0 has no network interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Capability {
    /// A monotonic clock.
    Clock,
    /// Random bytes.
    Random,
    /// One host-picked read-only directory, for sidecar ICC profiles or fonts.
    FsRead,
    /// One read-only descriptor for the opened source (native workers).
    Fd,
    /// A host-created presentation stream (`lt:stream`).
    Present,
    /// Frames from the host's hardware decode service.
    Hwdec,
}

impl Capability {
    /// Every capability, in manifest order.
    pub const ALL: [Self; 6] = [
        Self::Clock,
        Self::Random,
        Self::FsRead,
        Self::Fd,
        Self::Present,
        Self::Hwdec,
    ];

    /// The manifest spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Random => "random",
            Self::FsRead => "fs-read",
            Self::Fd => "fd",
            Self::Present => "present",
            Self::Hwdec => "hwdec",
        }
    }

    /// What the review shows the user.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Clock => "Read a monotonic clock",
            Self::Random => "Read random numbers",
            Self::FsRead => "Read one folder Leafturn picks, such as colour profiles or fonts",
            Self::Fd => "Read the opened file through a read-only descriptor",
            Self::Present => "Show frames through a stream Leafturn creates",
            Self::Hwdec => "Ask Leafturn's hardware decoder for frames",
        }
    }

    /// Reads a manifest spelling.
    ///
    /// # Errors
    ///
    /// [`CapabilityError::Reserved`] for `net`, otherwise
    /// [`CapabilityError::Unknown`] for a name outside the RFC.
    pub fn parse(name: &str) -> Result<Self, CapabilityError> {
        if name == "net" {
            return Err(CapabilityError::Reserved);
        }
        Self::ALL
            .into_iter()
            .find(|capability| capability.name() == name)
            .ok_or_else(|| CapabilityError::Unknown(name.into()))
    }

    /// Whether a plugin of `kind` may request it at all: a descriptor,
    /// a stream and hardware frames only make sense for a native worker.
    #[must_use]
    pub const fn applies_to(self, kind: PluginKind) -> bool {
        match self {
            Self::Clock | Self::Random | Self::FsRead => true,
            Self::Fd | Self::Present | Self::Hwdec => matches!(kind, PluginKind::Native),
        }
    }

    /// Whether this host provides it to a plugin of `kind`. The `lt:format`
    /// 1.0 world links no clock, random, directory, stream or hardware
    /// interface, so a plugin asking for one cannot be enabled yet; a native
    /// worker always receives its source as a descriptor.
    #[must_use]
    pub const fn provided_for(self, kind: PluginKind) -> bool {
        matches!((self, kind), (Self::Fd, PluginKind::Native))
    }
}

/// A manifest's or index entry's request does not follow the RFC.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CapabilityError {
    /// A name the RFC does not define.
    #[error("unknown capability `{0}`")]
    Unknown(String),
    /// `net`, which API 1.0 reserves.
    #[error("capability `net` is reserved and not implemented in API 1.0")]
    Reserved,
    /// A capability listed twice.
    #[error("capability `{0}` is listed twice")]
    Duplicate(&'static str),
    /// A capability that does not apply to the plugin's kind.
    #[error("capability `{capability}` does not apply to {kind} plugins")]
    WrongKind {
        /// The capability.
        capability: &'static str,
        /// The plugin kind.
        kind: &'static str,
    },
    /// A native plugin that does not ask for the descriptor it is given.
    #[error("native plugins receive sources as descriptors and must request `fd`")]
    MissingFd,
    /// A media class outside the WIT `media-class` enum.
    #[error("unknown media class `{0}`")]
    UnknownMedia(String),
    /// A media class listed twice.
    #[error("media class `{0}` is listed twice")]
    DuplicateMedia(&'static str),
    /// A plugin that provides no media class.
    #[error("a plugin must provide at least one media class")]
    NoMedia,
    /// A memory ceiling outside the kind's range.
    #[error("memory-mib {requested} is outside 1..={max} for {kind} plugins")]
    Memory {
        /// What the manifest asked for.
        requested: u32,
        /// The kind's ceiling.
        max: u32,
        /// The plugin kind.
        kind: &'static str,
    },
}

/// Media classes in WIT declaration order, with their manifest spellings.
const MEDIA: [(MediaClass, &str); 7] = [
    (MediaClass::Still, "still"),
    (MediaClass::AnimatedRaster, "animated-raster"),
    (MediaClass::Archive, "archive"),
    (MediaClass::Document, "document"),
    (MediaClass::Video, "video"),
    (MediaClass::Audio, "audio"),
    (MediaClass::Model3d, "model3d"),
];

fn media_rank(media: MediaClass) -> usize {
    MEDIA
        .iter()
        .position(|(class, _)| *class == media)
        .expect("MEDIA lists every class")
}

/// The manifest spelling of a media class: its WIT name.
#[must_use]
pub fn media_name(media: MediaClass) -> &'static str {
    MEDIA[media_rank(media)].1
}

/// Reads a media class's WIT name.
#[must_use]
pub fn parse_media(name: &str) -> Option<MediaClass> {
    MEDIA
        .iter()
        .find_map(|(class, spelling)| (*spelling == name).then_some(*class))
}

/// The default and largest memory ceiling, in MiB, for each kind. A Wasm
/// ceiling caps each instance's linear memory (PLAN §6.3: 256 MiB, up to
/// 1 GiB on request); a native one caps the worker's address space, which
/// includes its code and thread stacks.
pub(crate) const fn memory_range(kind: PluginKind) -> (u32, u32) {
    match kind {
        PluginKind::Wasm => (256, 1024),
        PluginKind::Native => (1024, 4096),
    }
}

/// Reads a request: media class names, capability names and an optional
/// memory ceiling, checked for `kind`.
///
/// # Errors
///
/// The first part of the request that breaks the RFC.
pub(crate) fn parse_request(
    kind: PluginKind,
    media: &[String],
    capabilities: &[String],
    memory_mib: Option<u32>,
) -> Result<Grant, CapabilityError> {
    let mut classes = Vec::new();
    for name in media {
        let class = parse_media(name).ok_or_else(|| CapabilityError::UnknownMedia(name.clone()))?;
        if classes.contains(&class) {
            return Err(CapabilityError::DuplicateMedia(media_name(class)));
        }
        classes.push(class);
    }
    if classes.is_empty() {
        return Err(CapabilityError::NoMedia);
    }
    let mut named = BTreeSet::new();
    for name in capabilities {
        let capability = Capability::parse(name)?;
        if !capability.applies_to(kind) {
            return Err(CapabilityError::WrongKind {
                capability: capability.name(),
                kind: kind.name(),
            });
        }
        if !named.insert(capability) {
            return Err(CapabilityError::Duplicate(capability.name()));
        }
    }
    if kind == PluginKind::Native && !named.contains(&Capability::Fd) {
        return Err(CapabilityError::MissingFd);
    }
    let (default, max) = memory_range(kind);
    let memory_mib = memory_mib.unwrap_or(default);
    if !(1..=max).contains(&memory_mib) {
        return Err(CapabilityError::Memory {
            requested: memory_mib,
            max,
            kind: kind.name(),
        });
    }
    Ok(Grant::new(classes, named, memory_mib))
}

/// What a plugin may do: the media classes it may claim, its named
/// capabilities and its memory ceiling. A manifest requests one, the user
/// approves one, and a loaded plugin runs inside the approved one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    media: Vec<MediaClass>,
    capabilities: BTreeSet<Capability>,
    memory_mib: u32,
}

impl Grant {
    /// A grant of these media classes, capabilities and memory ceiling.
    #[must_use]
    pub fn new(
        media: impl IntoIterator<Item = MediaClass>,
        capabilities: impl IntoIterator<Item = Capability>,
        memory_mib: u32,
    ) -> Self {
        let mut media: Vec<_> = media.into_iter().collect();
        media.sort_by_key(|class| media_rank(*class));
        media.dedup();
        Self {
            media,
            capabilities: capabilities.into_iter().collect(),
            memory_mib,
        }
    }

    /// The media classes, in WIT order.
    #[must_use]
    pub fn media(&self) -> &[MediaClass] {
        &self.media
    }

    /// The named capabilities.
    #[must_use]
    pub const fn capabilities(&self) -> &BTreeSet<Capability> {
        &self.capabilities
    }

    /// The memory ceiling in MiB.
    #[must_use]
    pub const fn memory_mib(&self) -> u32 {
        self.memory_mib
    }

    /// The memory ceiling in bytes.
    #[must_use]
    pub const fn memory_bytes(&self) -> u64 {
        (self.memory_mib as u64) << 20
    }

    /// Whether the grant lets the plugin claim `media`.
    #[must_use]
    pub fn allows_media(&self, media: MediaClass) -> bool {
        self.media.contains(&media)
    }

    /// What `requested` asks for beyond this grant.
    #[must_use]
    pub fn expansion(&self, requested: &Self) -> GrantDiff {
        GrantDiff {
            media: requested
                .media
                .iter()
                .copied()
                .filter(|class| !self.allows_media(*class))
                .collect(),
            capabilities: requested
                .capabilities
                .difference(&self.capabilities)
                .copied()
                .collect(),
            memory_mib: (requested.memory_mib > self.memory_mib)
                .then_some((self.memory_mib, requested.memory_mib)),
        }
    }

    /// Whether `requested` asks for nothing beyond this grant.
    #[must_use]
    pub fn covers(&self, requested: &Self) -> bool {
        self.expansion(requested).is_empty()
    }

    /// One line per part of the grant, as the review lists it.
    #[must_use]
    pub fn describe(&self) -> Vec<String> {
        let media: Vec<_> = self.media.iter().map(|class| media_name(*class)).collect();
        let mut lines = vec![format!("Opens: {}", media.join(", "))];
        lines.extend(
            self.capabilities
                .iter()
                .map(|capability| format!("{} ({})", capability.summary(), capability.name())),
        );
        lines.push(format!("Memory up to {} MiB", self.memory_mib));
        lines
    }
}

/// What a request adds to a grant: the parts that need review.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrantDiff {
    /// Media classes it would newly claim.
    pub media: Vec<MediaClass>,
    /// Capabilities it would newly use.
    pub capabilities: Vec<Capability>,
    /// The granted and the requested memory ceiling, when it asks for more.
    pub memory_mib: Option<(u32, u32)>,
}

impl GrantDiff {
    /// Whether the request adds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.media.is_empty() && self.capabilities.is_empty() && self.memory_mib.is_none()
    }

    /// One line per addition, as the review lists it.
    #[must_use]
    pub fn describe(&self) -> Vec<String> {
        let mut lines: Vec<_> = self
            .media
            .iter()
            .map(|class| format!("Newly opens {}", media_name(*class)))
            .collect();
        lines.extend(
            self.capabilities
                .iter()
                .map(|capability| format!("New: {} ({})", capability.summary(), capability.name())),
        );
        if let Some((granted, requested)) = self.memory_mib {
            lines.push(format!("Memory from {granted} to {requested} MiB"));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn capability_names_round_trip_and_net_is_reserved() {
        for capability in Capability::ALL {
            assert_eq!(Capability::parse(capability.name()), Ok(capability));
            assert!(!capability.summary().is_empty());
        }
        assert_eq!(Capability::parse("net"), Err(CapabilityError::Reserved));
        assert_eq!(
            Capability::parse("camera"),
            Err(CapabilityError::Unknown("camera".into()))
        );
    }

    #[test]
    fn only_native_workers_receive_descriptors_streams_and_hardware_frames() {
        let native_only = [Capability::Fd, Capability::Present, Capability::Hwdec];
        for capability in Capability::ALL {
            assert!(capability.applies_to(PluginKind::Native));
            assert_eq!(
                capability.applies_to(PluginKind::Wasm),
                !native_only.contains(&capability)
            );
            assert_eq!(
                capability.provided_for(PluginKind::Native),
                capability == Capability::Fd
            );
            assert!(!capability.provided_for(PluginKind::Wasm));
        }
    }

    #[test]
    fn media_names_are_the_wit_spellings() {
        for (class, name) in MEDIA {
            assert_eq!(media_name(class), name);
            assert_eq!(parse_media(name), Some(class));
        }
        assert_eq!(parse_media("Still"), None);
    }

    #[test]
    fn requests_are_checked_for_their_kind() {
        let wasm =
            parse_request(PluginKind::Wasm, &strings(&["archive", "still"]), &[], None).unwrap();
        assert_eq!(wasm.media(), [MediaClass::Still, MediaClass::Archive]);
        assert_eq!(wasm.memory_mib(), 256);
        assert_eq!(wasm.memory_bytes(), 256 << 20);
        let native = parse_request(
            PluginKind::Native,
            &strings(&["document"]),
            &strings(&["fd"]),
            Some(2048),
        )
        .unwrap();
        assert_eq!(native.capabilities().len(), 1);
        assert_eq!(native.memory_mib(), 2048);
        assert_eq!(
            parse_request(PluginKind::Native, &strings(&["still"]), &[], None)
                .unwrap_err()
                .to_string(),
            "native plugins receive sources as descriptors and must request `fd`"
        );
        type Case<'a> = (
            PluginKind,
            &'a [&'a str],
            &'a [&'a str],
            Option<u32>,
            CapabilityError,
        );
        let cases: [Case; 7] = [
            (PluginKind::Wasm, &[], &[], None, CapabilityError::NoMedia),
            (
                PluginKind::Wasm,
                &["picture"],
                &[],
                None,
                CapabilityError::UnknownMedia("picture".into()),
            ),
            (
                PluginKind::Wasm,
                &["still", "still"],
                &[],
                None,
                CapabilityError::DuplicateMedia("still"),
            ),
            (
                PluginKind::Wasm,
                &["still"],
                &["fd"],
                None,
                CapabilityError::WrongKind {
                    capability: "fd",
                    kind: "wasm",
                },
            ),
            (
                PluginKind::Wasm,
                &["still"],
                &["clock", "clock"],
                None,
                CapabilityError::Duplicate("clock"),
            ),
            (
                PluginKind::Wasm,
                &["still"],
                &[],
                Some(1025),
                CapabilityError::Memory {
                    requested: 1025,
                    max: 1024,
                    kind: "wasm",
                },
            ),
            (
                PluginKind::Native,
                &["still"],
                &["fd"],
                Some(0),
                CapabilityError::Memory {
                    requested: 0,
                    max: 4096,
                    kind: "native",
                },
            ),
        ];
        for (kind, media, capabilities, memory, expected) in cases {
            assert_eq!(
                parse_request(kind, &strings(media), &strings(capabilities), memory),
                Err(expected)
            );
        }
        assert_eq!(
            parse_request(
                PluginKind::Wasm,
                &strings(&["still"]),
                &strings(&["net"]),
                None
            ),
            Err(CapabilityError::Reserved)
        );
    }

    #[test]
    fn expansions_name_exactly_what_a_request_adds() {
        let granted = Grant::new([MediaClass::Still], [Capability::Clock], 256);
        let same = Grant::new([MediaClass::Still, MediaClass::Still], [], 128);
        assert!(granted.covers(&same), "a smaller request needs no review");
        assert_eq!(same.media(), [MediaClass::Still]);
        let wider = Grant::new(
            [MediaClass::Archive, MediaClass::Still],
            [Capability::Clock, Capability::Random],
            512,
        );
        let diff = granted.expansion(&wider);
        assert_eq!(
            diff,
            GrantDiff {
                media: vec![MediaClass::Archive],
                capabilities: vec![Capability::Random],
                memory_mib: Some((256, 512)),
            }
        );
        assert!(!diff.is_empty());
        assert!(!granted.covers(&wider));
        assert_eq!(
            diff.describe(),
            [
                "Newly opens archive",
                "New: Read random numbers (random)",
                "Memory from 256 to 512 MiB"
            ]
        );
        assert!(GrantDiff::default().describe().is_empty());
        assert_eq!(
            wider.describe(),
            [
                "Opens: still, archive",
                "Read a monotonic clock (clock)",
                "Read random numbers (random)",
                "Memory up to 512 MiB"
            ]
        );
        assert!(wider.allows_media(MediaClass::Archive));
        assert!(!granted.allows_media(MediaClass::Archive));
    }
}
