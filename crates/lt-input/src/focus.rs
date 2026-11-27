//! The ring of focus regions that F6 cycles.
//!
//! A reader window has a content area and docks, and auto-hide chrome that
//! comes and goes. [`FocusRing`] keeps the order, skips regions that cannot
//! take focus right now, and reports which binding scopes the focused region
//! contributes. It never traps focus: when the focused region stops being
//! focusable the ring moves on.

use crate::chord::{Chord, Key, Modifiers, NamedKey};

/// The scope every region falls back to.
pub const GLOBAL_SCOPE: &str = "global";

/// The scope active when magnifying glass (loupe) mode is open over the page.
pub const VIEWER_LOUPE_SCOPE: &str = "viewer.loupe";

/// A region's identity, such as `content` or `dock.left`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RegionId(String);

impl RegionId {
    /// Wrap a non-empty name.
    pub fn new(name: impl Into<String>) -> Result<Self, FocusError> {
        let name = name.into();
        if name.is_empty() {
            Err(FocusError::EmptyRegionName)
        } else {
            Ok(Self(name))
        }
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How to build one region.
#[derive(Clone, Debug)]
pub struct RegionSpec {
    /// The region's identity.
    pub id: RegionId,
    /// Binding scopes the region adds, innermost first (`panel.bookshelf`).
    pub scopes: Vec<String>,
    /// Whether the region can take focus now.
    pub focusable: bool,
}

/// The direction F6 moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Towards the end of the ring.
    Forward,
    /// Towards the start.
    Backward,
}

/// Why a ring operation failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FocusError {
    /// A region name was empty.
    #[error("a focus region needs a name")]
    EmptyRegionName,
    /// Two regions share a name.
    #[error("focus region {0:?} appears twice")]
    DuplicateRegion(String),
    /// No region has the name.
    #[error("no focus region {0:?}")]
    UnknownRegion(String),
    /// The region exists but cannot take focus now.
    #[error("focus region {0:?} cannot take focus now")]
    NotFocusable(String),
}

/// An ordered ring of focus regions and the one that holds focus.
#[derive(Clone, Debug)]
pub struct FocusRing {
    regions: Vec<RegionSpec>,
    current: Option<usize>,
}

impl FocusRing {
    /// A ring in the given order, with focus on the first focusable region.
    pub fn new(regions: Vec<RegionSpec>) -> Result<Self, FocusError> {
        for (index, region) in regions.iter().enumerate() {
            if regions[..index]
                .iter()
                .any(|earlier| earlier.id == region.id)
            {
                return Err(FocusError::DuplicateRegion(region.id.as_str().to_owned()));
            }
        }
        let current = regions.iter().position(|region| region.focusable);
        Ok(Self { regions, current })
    }

    /// The region that holds focus, if any region can.
    pub fn current(&self) -> Option<&RegionId> {
        self.current.map(|index| &self.regions[index].id)
    }

    /// Move focus to a named region.
    pub fn focus(&mut self, id: &RegionId) -> Result<(), FocusError> {
        let index = self.index_of(id)?;
        if !self.regions[index].focusable {
            return Err(FocusError::NotFocusable(id.as_str().to_owned()));
        }
        self.current = Some(index);
        Ok(())
    }

    /// Move to the next or previous focusable region, wrapping around.
    pub fn cycle(&mut self, direction: Direction) -> Option<&RegionId> {
        let count = self.regions.len();
        if count == 0 {
            return None;
        }
        let start = self.current.unwrap_or(match direction {
            Direction::Forward => count - 1,
            Direction::Backward => 0,
        });
        let step = |offset: usize| match direction {
            Direction::Forward => (start + offset) % count,
            Direction::Backward => (start + count - offset) % count,
        };
        self.current = (1..=count)
            .map(step)
            .find(|index| self.regions[*index].focusable);
        self.current()
    }

    /// Act on F6 (forward) and Shift+F6 (backward); other chords do nothing.
    pub fn handle(&mut self, chord: &Chord) -> Option<&RegionId> {
        let plain = Modifiers {
            shift: chord.modifiers.shift,
            ..Modifiers::default()
        };
        if chord.key != Key::Named(NamedKey::Function(6)) || chord.modifiers != plain {
            return None;
        }
        let direction = if plain.shift {
            Direction::Backward
        } else {
            Direction::Forward
        };
        self.cycle(direction)
    }

    /// Allow or forbid focus on a region, for example as a bar hides. When the
    /// focused region becomes unfocusable, focus moves to the next one, and
    /// the new holder is returned.
    pub fn set_focusable(
        &mut self,
        id: &RegionId,
        focusable: bool,
    ) -> Result<Option<&RegionId>, FocusError> {
        let index = self.index_of(id)?;
        self.regions[index].focusable = focusable;
        if self.current == Some(index) && !focusable {
            return Ok(self.cycle(Direction::Forward));
        }
        if self.current.is_none() && focusable {
            self.current = Some(index);
        }
        Ok(self.current())
    }

    /// The binding scopes in force, innermost first, ending in `global`.
    pub fn scope_chain(&self) -> Vec<&str> {
        let own = self
            .current
            .iter()
            .flat_map(|index| self.regions[*index].scopes.iter().map(String::as_str));
        own.chain(std::iter::once(GLOBAL_SCOPE)).collect()
    }

    fn index_of(&self, id: &RegionId) -> Result<usize, FocusError> {
        self.regions
            .iter()
            .position(|region| &region.id == id)
            .ok_or_else(|| FocusError::UnknownRegion(id.as_str().to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> RegionId {
        RegionId::new(name).unwrap()
    }

    fn spec(name: &str, scopes: &[&str], focusable: bool) -> RegionSpec {
        RegionSpec {
            id: id(name),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            focusable,
        }
    }

    fn ring() -> FocusRing {
        FocusRing::new(vec![
            spec("content", &["viewer"], true),
            spec("dock.left", &["panel.bookshelf", "panel"], true),
            spec("bar.bottom", &["bar"], false),
            spec("dock.right", &["panel.info", "panel"], true),
        ])
        .unwrap()
    }

    fn held(ring: &FocusRing) -> &str {
        ring.current().unwrap().as_str()
    }

    #[test]
    fn focus_starts_on_the_first_focusable_region() {
        let ring = FocusRing::new(vec![spec("a", &[], false), spec("b", &[], true)]).unwrap();
        assert_eq!(held(&ring), "b");
    }

    #[test]
    fn forward_cycling_skips_unfocusable_regions_and_wraps() {
        let mut ring = ring();
        let visited: Vec<_> = (0..4)
            .map(|_| ring.cycle(Direction::Forward).unwrap().as_str().to_owned())
            .collect();
        assert_eq!(visited, ["dock.left", "dock.right", "content", "dock.left"]);
    }

    #[test]
    fn backward_cycling_runs_the_ring_in_reverse() {
        let mut ring = ring();
        let visited: Vec<_> = (0..4)
            .map(|_| ring.cycle(Direction::Backward).unwrap().as_str().to_owned())
            .collect();
        assert_eq!(
            visited,
            ["dock.right", "dock.left", "content", "dock.right"]
        );
    }

    #[test]
    fn f6_and_shift_f6_cycle_and_other_chords_do_not() {
        let mut ring = ring();
        assert_eq!(
            ring.handle(&"F6".parse().unwrap()).unwrap().as_str(),
            "dock.left"
        );
        assert_eq!(
            ring.handle(&"Shift+F6".parse().unwrap()).unwrap().as_str(),
            "content"
        );
        assert!(ring.handle(&"Ctrl+F6".parse().unwrap()).is_none());
        assert!(ring.handle(&"F5".parse().unwrap()).is_none());
        assert_eq!(held(&ring), "content");
    }

    #[test]
    fn focusing_a_region_directly_needs_it_to_exist_and_be_focusable() {
        let mut ring = ring();
        ring.focus(&id("dock.right")).unwrap();
        assert_eq!(held(&ring), "dock.right");
        assert_eq!(
            ring.focus(&id("bar.bottom")),
            Err(FocusError::NotFocusable("bar.bottom".into()))
        );
        assert_eq!(
            ring.focus(&id("nope")),
            Err(FocusError::UnknownRegion("nope".into()))
        );
        assert_eq!(held(&ring), "dock.right");
    }

    #[test]
    fn scopes_run_from_the_focused_region_out_to_global() {
        let mut ring = ring();
        assert_eq!(ring.scope_chain(), ["viewer", "global"]);
        ring.focus(&id("dock.left")).unwrap();
        assert_eq!(ring.scope_chain(), ["panel.bookshelf", "panel", "global"]);
    }

    #[test]
    fn hiding_the_focused_region_moves_focus_on_instead_of_trapping_it() {
        let mut ring = ring();
        ring.focus(&id("dock.left")).unwrap();
        let moved = ring.set_focusable(&id("dock.left"), false).unwrap();
        assert_eq!(moved.unwrap().as_str(), "dock.right");
        assert_eq!(
            ring.focus(&id("dock.left")),
            Err(FocusError::NotFocusable("dock.left".into()))
        );
    }

    #[test]
    fn making_an_unfocused_region_unfocusable_leaves_focus_alone() {
        let mut ring = ring();
        let still = ring.set_focusable(&id("dock.right"), false).unwrap();
        assert_eq!(still.unwrap().as_str(), "content");
    }

    #[test]
    fn a_ring_with_nothing_focusable_has_no_holder_until_one_becomes_focusable() {
        let mut ring =
            FocusRing::new(vec![spec("a", &["x"], false), spec("b", &[], false)]).unwrap();
        assert!(ring.current().is_none());
        assert!(ring.cycle(Direction::Forward).is_none());
        assert!(ring.cycle(Direction::Backward).is_none());
        assert_eq!(ring.scope_chain(), ["global"]);
        let holder = ring.set_focusable(&id("b"), true).unwrap();
        assert_eq!(holder.unwrap().as_str(), "b");
    }

    #[test]
    fn the_last_focusable_region_hiding_leaves_no_holder() {
        let mut ring = FocusRing::new(vec![spec("a", &[], true), spec("b", &[], false)]).unwrap();
        assert!(ring.set_focusable(&id("a"), false).unwrap().is_none());
    }

    #[test]
    fn an_empty_ring_has_no_focus_to_cycle() {
        let mut ring = FocusRing::new(vec![]).unwrap();
        assert!(ring.cycle(Direction::Forward).is_none());
        assert!(ring.handle(&"F6".parse().unwrap()).is_none());
    }

    #[test]
    fn duplicate_and_empty_names_are_rejected() {
        let twice = FocusRing::new(vec![spec("a", &[], true), spec("a", &[], true)]);
        assert_eq!(twice.unwrap_err(), FocusError::DuplicateRegion("a".into()));
        assert_eq!(RegionId::new(""), Err(FocusError::EmptyRegionName));
        let mut ring = ring();
        assert_eq!(
            ring.set_focusable(&id("zz"), true).unwrap_err(),
            FocusError::UnknownRegion("zz".into())
        );
        for error in [
            FocusError::EmptyRegionName,
            FocusError::NotFocusable("x".into()),
            FocusError::DuplicateRegion("x".into()),
        ] {
            assert!(!error.to_string().is_empty());
        }
    }
}
