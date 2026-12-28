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

pub use ports::{
    ContinuityEventPublisher, ContinuityLlmPort, ContinuityPort, ContinuityWikiPort,
};
pub use service::DefaultContinuityEngine;
