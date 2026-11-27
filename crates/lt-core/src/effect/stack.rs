//! The ordered layer stack (`ImageEffectConfig`) and the chain of passes it
//! resolves to.

use std::fmt;

use super::{Effect, EffectCache, EffectType, ParamError};

/// Most layers a stack holds (`EffectLayerCollection.MaxLayerCount`).
pub const MAX_LAYERS: usize = 10;

/// One layer (`EffectLayer`): an effect, or none, that can be switched off.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectLayer {
    /// Whether the layer runs. Upstream's default is on.
    pub enabled: bool,
    /// The effect, or `None` for upstream's `EffectType.None`.
    pub effect: Option<Effect>,
}

impl Default for EffectLayer {
    fn default() -> Self {
        Self {
            enabled: true,
            effect: None,
        }
    }
}

impl EffectLayer {
    /// The layer's effect type, `None` when it has no effect.
    #[must_use]
    pub fn kind(&self) -> Option<EffectType> {
        self.effect.as_ref().map(Effect::kind)
    }
}

/// The effect settings of one profile (`ImageEffectConfig`): a master
/// switch and one to ten layers.
///
/// Layers are listed top first, as upstream's panel lists them: a new layer
/// goes on top, and the top layer runs last. Upstream nests each layer's
/// WPF effect around the next (`PageFrames.EffectPanel`), so the image
/// passes through the bottom layer first.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectStack {
    /// `ImageEffect.IsEnabled`: whether any layer runs. Upstream's default
    /// is off.
    pub enabled: bool,
    /// The layers, top first.
    pub layers: Vec<EffectLayer>,
}

impl Default for EffectStack {
    /// One empty layer, switched off, as upstream's initialiser has it.
    fn default() -> Self {
        Self {
            enabled: false,
            layers: vec![EffectLayer::default()],
        }
    }
}

/// Why a stack cannot be used as it is.
#[derive(Clone, Debug, PartialEq)]
pub enum StackError {
    /// A stack needs one to ten layers.
    LayerCount(usize),
    /// A layer's effect has a parameter out of bounds.
    Param {
        /// The layer, top first.
        layer: usize,
        /// What is wrong with it.
        error: ParamError,
    },
}

impl fmt::Display for StackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LayerCount(count) => {
                write!(
                    f,
                    "an effect stack has 1 to {MAX_LAYERS} layers, not {count}"
                )
            }
            Self::Param { layer, error } => write!(f, "layer {}: {error}", layer + 1),
        }
    }
}

impl std::error::Error for StackError {}

impl EffectStack {
    /// The passes to run, in order: nothing while the stack is off, and
    /// otherwise every enabled layer's effect from the bottom layer up.
    #[must_use]
    pub fn chain(&self) -> EffectChain {
        if !self.enabled {
            return EffectChain::default();
        }
        EffectChain {
            passes: self
                .layers
                .iter()
                .rev()
                .filter(|layer| layer.enabled)
                .filter_map(|layer| layer.effect.as_ref().map(Effect::sanitized))
                .collect(),
        }
    }

    /// Checks the layer count and every effect's parameters.
    ///
    /// # Errors
    ///
    /// The first problem found, top layer first.
    pub fn validate(&self) -> Result<(), StackError> {
        if !(1..=MAX_LAYERS).contains(&self.layers.len()) {
            return Err(StackError::LayerCount(self.layers.len()));
        }
        for (layer, entry) in self.layers.iter().enumerate() {
            if let Some(effect) = &entry.effect {
                effect
                    .validate()
                    .map_err(|error| StackError::Param { layer, error })?;
            }
        }
        Ok(())
    }

    /// Whether another layer fits.
    #[must_use]
    pub fn can_add(&self) -> bool {
        self.layers.len() < MAX_LAYERS
    }

    /// Adds an empty layer on top (`EffectLayerCollection.CreateNew`).
    /// Returns whether one was added.
    pub fn add(&mut self) -> bool {
        if !self.can_add() {
            return false;
        }
        self.layers.insert(0, EffectLayer::default());
        true
    }

    /// Whether layer `index` exists and is not the last one left.
    #[must_use]
    pub fn can_remove(&self, index: usize) -> bool {
        index < self.layers.len() && self.layers.len() > 1
    }

    /// Removes layer `index`, remembering its parameters in `cache` as
    /// upstream's `Delete` does. Returns whether it was removed.
    pub fn remove(&mut self, index: usize, cache: &mut EffectCache) -> bool {
        if !self.can_remove(index) {
            return false;
        }
        let layer = self.layers.remove(index);
        if let Some(effect) = layer.effect {
            cache.store(effect);
        }
        true
    }

    /// Whether layer `index` can move up.
    #[must_use]
    pub fn can_move_up(&self, index: usize) -> bool {
        index > 0 && index < self.layers.len()
    }

    /// Moves layer `index` up one place. Returns whether it moved.
    pub fn move_up(&mut self, index: usize) -> bool {
        if !self.can_move_up(index) {
            return false;
        }
        self.layers.swap(index, index - 1);
        true
    }

    /// Whether layer `index` can move down.
    #[must_use]
    pub fn can_move_down(&self, index: usize) -> bool {
        index + 1 < self.layers.len()
    }

    /// Moves layer `index` down one place. Returns whether it moved.
    pub fn move_down(&mut self, index: usize) -> bool {
        if !self.can_move_down(index) {
            return false;
        }
        self.layers.swap(index, index + 1);
        true
    }

    /// Changes the effect of layer `index`, as upstream's
    /// `EffectLayer.EffectType` setter does: the old effect's parameters go
    /// to `cache`, the new effect comes from `cache` unless another layer
    /// already shows that type (then it starts from the defaults), and the
    /// layer is switched on. Returns whether anything changed.
    pub fn set_kind(
        &mut self,
        index: usize,
        kind: Option<EffectType>,
        cache: &mut EffectCache,
    ) -> bool {
        let Some(layer) = self.layers.get(index) else {
            return false;
        };
        if layer.kind() == kind {
            return false;
        }
        let shown_elsewhere = kind.is_some_and(|kind| {
            self.layers
                .iter()
                .enumerate()
                .any(|(other, layer)| other != index && layer.kind() == Some(kind))
        });
        let layer = &mut self.layers[index];
        if let Some(old) = layer.effect.take() {
            cache.store(old);
        }
        layer.effect = kind.map(|kind| {
            if shown_elsewhere {
                kind.default_effect()
            } else {
                cache.get(kind)
            }
        });
        layer.enabled = true;
        true
    }

    /// Restores the defaults of layer `index`'s effect
    /// (`EffectLayer.Reset`). Returns whether anything changed.
    pub fn reset(&mut self, index: usize) -> bool {
        let Some(effect) = self
            .layers
            .get_mut(index)
            .and_then(|layer| layer.effect.as_mut())
        else {
            return false;
        };
        let defaults = effect.kind().default_effect();
        let changed = *effect != defaults;
        *effect = defaults;
        changed
    }
}

/// The resolved passes of a stack, in the order they run. Display, export
/// and print evaluate the same chain.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectChain {
    passes: Vec<Effect>,
}

impl EffectChain {
    /// A chain of `passes`, run first to last. Each pass is sanitized, so
    /// every parameter lies within its bounds.
    #[must_use]
    pub fn new(passes: impl IntoIterator<Item = Effect>) -> Self {
        Self {
            passes: passes
                .into_iter()
                .map(|effect| effect.sanitized())
                .collect(),
        }
    }

    /// The passes, first to run first.
    #[must_use]
    pub fn passes(&self) -> &[Effect] {
        &self.passes
    }

    /// Whether the chain leaves the image as it is.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.passes.is_empty()
    }
}
