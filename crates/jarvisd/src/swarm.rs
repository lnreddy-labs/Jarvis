//! Thin compatibility re-export shim for `crate::missions::swarm`.
//!
//! All swarm orchestration logic now lives in `crates/jarvisd/src/missions/swarm.rs`
//! (Layer 4B) alongside the Mission engine, budget watchdog, and recovery sweep.

pub use crate::missions::swarm::*;
