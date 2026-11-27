//! Named effect profiles (`EffectProfileCollection`) and the parameters a
//! layer remembers per effect type (`EffectUnitCache`).

use std::{collections::BTreeMap, fmt};

use super::{Effect, EffectStack, EffectType, StackError};

/// The id of the profile every collection keeps, which cannot be renamed or
/// deleted.
pub const DEFAULT_PROFILE_ID: i32 = 0;
/// The most profiles a collection keeps. Upstream sets no limit; the panel
/// lists every profile at once, and a settings file is untrusted input.
pub const MAX_PROFILES: usize = 64;
/// The largest id a new profile gets. Ids count up from 1 and start over
/// here, as upstream's counter is kept modulo this value.
const MAX_ID: i32 = 0xFFFF;
/// The name a new profile starts from, before a number makes it unique
/// (upstream's `Word.Profile` + " 1").
const NEW_NAME: &str = "Profile 1";
/// What a profile without a name is called (`Word.Default`).
const DEFAULT_NAME: &str = "Default";

/// A named set of effect settings (`EffectProfile`). Upstream's profiles
/// also carry custom size, trim, dot keeping, resize filter and grid
/// settings, which their own ledger rows track.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectProfile {
    /// The id `BookSetting.EffectProfileId` selects it by.
    pub id: i32,
    /// The user's name for it; empty for the default profile.
    pub name: String,
    /// Its effects.
    pub effects: EffectStack,
}

impl EffectProfile {
    /// The name lists show: the profile's own, or "Default" when it has
    /// none.
    #[must_use]
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            DEFAULT_NAME
        } else {
            &self.name
        }
    }
}

/// Every profile and the counter new ids start from
/// (`EffectProfileCollectionConfig`).
#[derive(Clone, Debug, PartialEq)]
pub struct EffectProfiles {
    /// `IdCounter`: the last id handed out, modulo 65535. A counter below 0
    /// starts the ids over.
    pub id_counter: i32,
    /// `Profiles`, in the order they were made.
    pub profiles: Vec<EffectProfile>,
}

impl Default for EffectProfiles {
    /// One unnamed profile with id 0, as upstream's initialiser has it.
    fn default() -> Self {
        Self {
            id_counter: 0,
            profiles: vec![EffectProfile::default()],
        }
    }
}

/// Why a profile collection cannot be used as it is.
#[derive(Clone, Debug, PartialEq)]
pub enum ProfileError {
    /// A collection keeps at least one profile.
    Empty,
    /// A collection keeps at most [`MAX_PROFILES`] profiles.
    TooMany(usize),
    /// Two profiles share an id.
    DuplicateId(i32),
    /// The default profile has no name of its own.
    NamedDefault,
    /// A profile's effects are invalid.
    Stack {
        /// The profile's id.
        id: i32,
        /// What is wrong with its effects.
        error: StackError,
    },
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("there must be at least one effect profile"),
            Self::TooMany(count) => write!(
                f,
                "there are {count} effect profiles, and at most {MAX_PROFILES} are kept"
            ),
            Self::DuplicateId(id) => write!(f, "two effect profiles have id {id}"),
            Self::NamedDefault => {
                write!(
                    f,
                    "the default effect profile (id {DEFAULT_PROFILE_ID}) has no name"
                )
            }
            Self::Stack { id, error } => write!(f, "effect profile {id}: {error}"),
        }
    }
}

impl std::error::Error for ProfileError {}

impl EffectProfiles {
    /// Checks that there is a profile and not too many, that ids are unique,
    /// that the default profile has no name and that every stack is valid.
    ///
    /// # Errors
    ///
    /// The first problem found, in profile order.
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.profiles.is_empty() {
            return Err(ProfileError::Empty);
        }
        if self.profiles.len() > MAX_PROFILES {
            return Err(ProfileError::TooMany(self.profiles.len()));
        }
        for (index, profile) in self.profiles.iter().enumerate() {
            if self.profiles[..index]
                .iter()
                .any(|other| other.id == profile.id)
            {
                return Err(ProfileError::DuplicateId(profile.id));
            }
            if profile.id == DEFAULT_PROFILE_ID && !profile.name.is_empty() {
                return Err(ProfileError::NamedDefault);
            }
            profile
                .effects
                .validate()
                .map_err(|error| ProfileError::Stack {
                    id: profile.id,
                    error,
                })?;
        }
        Ok(())
    }

    /// The profile with `id`.
    #[must_use]
    pub fn get(&self, id: i32) -> Option<&EffectProfile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    /// The profile with `id`, mutably.
    pub fn get_mut(&mut self, id: i32) -> Option<&mut EffectProfile> {
        self.profiles.iter_mut().find(|profile| profile.id == id)
    }

    /// The profile a book selecting `id` uses, as upstream's
    /// `ResolveSelectedProfile` picks it: that profile, else the first one,
    /// else a new default profile added for the purpose.
    pub fn resolve(&mut self, id: i32) -> &mut EffectProfile {
        if self.profiles.is_empty() {
            self.profiles.push(EffectProfile::default());
        }
        let index = self
            .profiles
            .iter()
            .position(|profile| profile.id == id)
            .unwrap_or(0);
        &mut self.profiles[index]
    }

    /// Whether there is room for another profile.
    #[must_use]
    pub fn can_create(&self) -> bool {
        self.profiles.len() < MAX_PROFILES
    }

    /// Adds a profile with default effects and a fresh name
    /// (`CreateNew`). Returns its id, or `None` when the collection is full.
    pub fn create(&mut self) -> Option<i32> {
        if !self.can_create() {
            return None;
        }
        let id = self.unique_id();
        let name = self.unique_name(NEW_NAME);
        self.profiles.push(EffectProfile {
            id,
            name,
            effects: EffectStack::default(),
        });
        self.id_counter = id % MAX_ID;
        Some(id)
    }

    /// Adds a copy of profile `source`'s effects under a name derived from
    /// its own (`Clone`). Returns the new id, or `None` when `source` does
    /// not exist or the collection is full.
    pub fn duplicate(&mut self, source: i32) -> Option<i32> {
        if !self.can_create() {
            return None;
        }
        let original = self.get(source)?;
        let effects = original.effects.clone();
        let name = original.display_name().to_owned();
        let id = self.unique_id();
        let name = self.unique_name(&name);
        self.profiles.push(EffectProfile { id, name, effects });
        self.id_counter = id % MAX_ID;
        Some(id)
    }

    /// Whether profile `id` can be deleted: it exists, is not the default
    /// profile and is not the last one.
    #[must_use]
    pub fn can_delete(&self, id: i32) -> bool {
        id != DEFAULT_PROFILE_ID && self.profiles.len() > 1 && self.get(id).is_some()
    }

    /// Deletes profile `id` while `selected` is the profile in use. Returns
    /// the profile to use afterwards: the next one, or the previous one
    /// when the deleted profile was last, if it was in use, and `selected`
    /// otherwise. `None` when it cannot be deleted.
    pub fn delete(&mut self, id: i32, selected: i32) -> Option<i32> {
        if !self.can_delete(id) {
            return None;
        }
        let index = self.profiles.iter().position(|profile| profile.id == id)?;
        let next = if selected == id {
            let neighbour = if index + 1 < self.profiles.len() {
                index + 1
            } else {
                index - 1
            };
            self.profiles[neighbour].id
        } else {
            selected
        };
        self.profiles.remove(index);
        Some(next)
    }

    /// Whether profile `id` can be renamed: it exists and is not the default
    /// profile.
    #[must_use]
    pub fn can_rename(&self, id: i32) -> bool {
        id != DEFAULT_PROFILE_ID && self.get(id).is_some()
    }

    /// Renames profile `id`, numbering the name when another profile shows
    /// it already (`Rename`). Returns whether it was renamed.
    pub fn rename(&mut self, id: i32, name: &str) -> bool {
        if !self.can_rename(id) {
            return false;
        }
        let name = self.unique_name(name);
        self.get_mut(id).expect("checked above").name = name;
        true
    }

    /// The profile `offset` places from `selected` in list order, wrapping
    /// at either end (`GetNext`). `None` when `selected` is not a profile.
    #[must_use]
    pub fn step(&self, selected: i32, offset: isize) -> Option<i32> {
        let index = self
            .profiles
            .iter()
            .position(|profile| profile.id == selected)?;
        let len = self.profiles.len().cast_signed();
        // Reducing the offset first keeps the sum far from overflow.
        let index = (index.cast_signed() + offset.rem_euclid(len)).rem_euclid(len);
        Some(self.profiles[index.cast_unsigned()].id)
    }

    /// The first free id after the counter, from 1 to `MAX_ID`. A counter
    /// below 0 starts from the beginning, and one past `MAX_ID` is reduced,
    /// so a new profile never takes the default profile's id. There are
    /// fewer profiles than ids, so one is free.
    fn unique_id(&self) -> i32 {
        let mut id = self.id_counter.max(0) % MAX_ID;
        loop {
            id = id % MAX_ID + 1;
            if self.get(id).is_none() {
                return id;
            }
        }
    }

    /// Upstream's `CreateUniqueName`: the name itself while no profile
    /// shows it, otherwise its trailing number (or 1) counted up until no
    /// profile shows it.
    fn unique_name(&self, name: &str) -> String {
        if !self.shows(name) {
            return name.to_owned();
        }
        let (body, mut count) = name
            .rsplit_once(' ')
            .filter(|(body, digits)| {
                !body.is_empty()
                    && !digits.is_empty()
                    && digits.bytes().all(|byte| byte.is_ascii_digit())
            })
            .and_then(|(body, digits)| Some((body, digits.parse::<u64>().ok()?)))
            .unwrap_or((name, 1));
        loop {
            count = count.saturating_add(1);
            let candidate = format!("{body} {count}");
            if !self.shows(&candidate) {
                return candidate;
            }
        }
    }

    fn shows(&self, name: &str) -> bool {
        self.profiles
            .iter()
            .any(|profile| profile.display_name() == name)
    }
}

/// The parameters each effect type last had in a layer
/// (`EffectUnitCache`), so switching a layer away and back restores them.
/// Defaults are not kept.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectCache {
    entries: BTreeMap<EffectType, Effect>,
}

impl EffectCache {
    /// Remembers `effect` for its type, or forgets the type when `effect`
    /// holds its defaults.
    pub fn store(&mut self, effect: Effect) {
        let kind = effect.kind();
        if effect.is_default() {
            self.entries.remove(&kind);
        } else {
            self.entries.insert(kind, effect);
        }
    }

    /// The parameters remembered for `kind`, or its defaults.
    #[must_use]
    pub fn get(&self, kind: EffectType) -> Effect {
        self.entries
            .get(&kind)
            .cloned()
            .unwrap_or_else(|| kind.default_effect())
    }

    /// The remembered effects, in upstream type order.
    pub fn entries(&self) -> impl Iterator<Item = &Effect> {
        self.entries.values()
    }
}
