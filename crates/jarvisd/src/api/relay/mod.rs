//! Layer 6 — Interactive Remote Approval Relay & Two-Way Telegram Control.
//!
//! Decomposed into focused submodules while preserving the `crate::api::relay::*` API:
//! - `pages`: HTML confirmation/status page templates & content negotiation
//! - `http`: Axum HTTP handlers for approval links, Telegram webhook, and `/api/relay/test`
//! - `telegram_poller`: Outbound Telegram `getUpdates` long-poller & callback handlers
//! - `commands`: Telegram slash/bot command router & mission/approval formatters
//! - `chat_bridge`: Persistent two-way Telegram ↔ Jarvis thread chat bridge

mod chat_bridge;
mod commands;
mod http;
mod pages;
mod telegram_poller;

#[cfg(test)]
mod tests;

pub(super) use http::{
    confirm_approval_relay, get_approval_confirmation_page, telegram_webhook, test_relay,
};

pub use telegram_poller::spawn_telegram_poller;

fn short_id(id: &str) -> &str {
    let end = id
        .char_indices()
        .nth(8)
        .map(|(idx, _)| idx)
        .unwrap_or(id.len());
    &id[..end]
}

fn truncate_inline(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let cut: String = collapsed.chars().take(max_chars).collect();
    format!("{cut}…")
}
