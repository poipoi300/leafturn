//! Synthetic, redistributable fixtures generated from small seeds.
//!
//! Every byte comes from [`content::SplitMix64`] streams or from fixed name
//! tables, so a fixture is reproducible from this source alone and none is
//! committed.

pub mod catalog;
pub mod content;
pub mod damage;
pub mod hostname;
pub mod manifest;
pub mod names;
pub mod sevenz;
pub mod sparse;
pub mod zipfx;
