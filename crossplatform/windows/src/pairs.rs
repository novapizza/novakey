//! pairs.rs
//! The active language pair and the engine behind it.
//!
//! A plain enum rather than a trait: pairs that edit text in place and pairs
//! that compose in a floating box give the hook different results to act on,
//! and matching here makes the compiler point at every place that must care.

use novakey_core::TelexEngine;

pub enum ActivePair {
    /// Letters go straight into the app and are corrected with backspaces
    /// (English + Vietnamese).
    InPlace(TelexEngine),
}
