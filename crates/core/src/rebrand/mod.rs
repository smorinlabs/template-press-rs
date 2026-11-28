//! Core template-press rebranding primitives (M1–M5).
//!
//! All submodules are private and re-exported through the curated `template-press-rs-core`
//! crate root (`R04`).

pub(crate) mod identity;
#[cfg(feature = "config")]
pub(crate) mod languages;
pub(crate) mod matcher;
pub(crate) mod removal_types;
pub(crate) mod safety;
