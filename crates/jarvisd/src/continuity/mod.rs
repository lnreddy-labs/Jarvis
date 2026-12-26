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

pub use jarvis_core::{infer_scope_from_context, infer_zone_from_context};
pub use ports::{
    ContinuityEventPublisher, ContinuityLlmPort, ContinuityPort, ContinuityWikiPort,
};
pub use service::DefaultContinuityEngine;
