//! Package metadata.

/// Workspace-inherited package version shared across the core, library, and CLI crates
/// (`R22`, `R80`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
