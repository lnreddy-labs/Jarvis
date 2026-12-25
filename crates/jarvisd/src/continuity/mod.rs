pub mod collector;
pub mod consolidator;
pub mod extractor;
pub mod injector;
pub mod ports;
pub mod resolver;
pub mod service;
pub mod summarizer;
pub mod temporal;

#[cfg(test)]
mod tests;

pub use collector::{infer_scope_from_context, infer_zone_from_context};
pub use ports::ContinuityPort;
pub use service::DefaultContinuityEngine;
