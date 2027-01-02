//! Core template-press rebranding primitives (M1–M5).
//!
//! All submodules are private and re-exported through the curated `template-press-core`
//! crate root (`R04`).

#[cfg(feature = "config")]
pub(crate) mod cargo_manifest;
#[cfg(feature = "config")]
pub(crate) mod cargo_removal;
#[cfg(feature = "config")]
pub(crate) mod check_tools;
#[cfg(feature = "config")]
pub(crate) mod clean;
#[cfg(feature = "config")]
pub(crate) mod discovery;
#[cfg(feature = "config")]
pub(crate) mod doctor;
#[cfg(feature = "config")]
pub(crate) mod engine;
pub(crate) mod identity;
#[cfg(feature = "config")]
pub(crate) mod ignores;
pub(crate) mod inventory;
pub(crate) mod keep_names;
#[cfg(feature = "config")]
pub(crate) mod languages;
#[cfg(feature = "config")]
pub(crate) mod listed_commands;
pub(crate) mod matcher;
#[cfg(feature = "config")]
pub(crate) mod node_manifest;
pub(crate) mod pathing;
pub(crate) mod pipeline;
#[cfg(feature = "config")]
pub(crate) mod press_config;
#[cfg(feature = "config")]
pub(crate) mod receipt;
#[cfg(feature = "config")]
pub(crate) mod regen;
pub(crate) mod removal_types;
#[cfg(feature = "config")]
pub(crate) mod remove;
#[cfg(feature = "config")]
pub(crate) mod reset;
#[cfg(feature = "config")]
pub(crate) mod rule_checks;
#[cfg(feature = "config")]
pub(crate) mod rules;
pub(crate) mod rust_text;
pub(crate) mod safety;
#[cfg(feature = "config")]
pub(crate) mod sandbox;
#[cfg(feature = "config")]
pub(crate) mod self_remove;
#[cfg(feature = "config")]
mod shell_script;
#[cfg(feature = "config")]
pub(crate) mod substitutions;
#[cfg(feature = "config")]
pub(crate) mod synthesize;
#[cfg(feature = "config")]
pub(crate) mod verifier;
#[cfg(feature = "config")]
pub(crate) mod verify_config;
