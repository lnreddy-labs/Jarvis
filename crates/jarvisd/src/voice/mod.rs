mod briefing;
mod realtime;
mod stt;
mod tts;
mod types;

#[cfg(test)]
mod tests;

use crate::state::AgentRuntime;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use axum::Router;
use std::sync::Arc;

#[allow(unused_imports)]
pub use briefing::{build_mission_voice_briefing, format_mission_briefing_speech};
#[allow(unused_imports)]
pub use realtime::{
    build_gemini_live_ws_url, build_openai_realtime_sessions_url, build_openai_realtime_webrtc_url,
    build_realtime_voice_tools_gemini, build_realtime_voice_tools_openai,
    resolve_base_realtime_voice_instructions,
};
#[allow(unused_imports)]
pub use stt::{build_openai_multipart_body, mime_to_extension, normalize_mime_type};
#[allow(unused_imports)]
pub use tts::{build_azure_speech_url, build_openai_speech_url, sanitize_tts_text};
#[allow(unused_imports)]
pub use types::{
    azure_foundry_fallback_url, build_azure_transcription_url, build_openai_transcription_url,
    is_local_voice_endpoint, resolve_voice_secret, MissionVoiceBriefingItem,
    MissionVoiceBriefingResponse, PendingApprovalVoiceItem, RealtimeSessionRequest,
    RealtimeSessionResponse, RealtimeVoiceToolCallRequest, RealtimeVoiceToolCallResponse,
    SpeakRequest, TranscribeRequest, TranscribeResponse, VoiceStatusResponse,
    ALLOWED_REALTIME_VOICE_TOOLS, DEFAULT_GEMINI_LIVE_MODEL, DEFAULT_GEMINI_LIVE_VOICE,
    DEFAULT_OPENAI_REALTIME_MODEL, DEFAULT_OPENAI_REALTIME_VOICE, MAX_AUDIO_BYTES,
    MAX_TTS_TEXT_CHARS, SUPPORTED_NEURAL_TTS_VOICES,
};

#[allow(unused_imports)]
pub(crate) use types::{
    compute_voice_status, is_azure_voice_key_configured, is_custom_voice_key_configured,
    is_gemini_voice_key_configured, is_openai_voice_key_configured, resolve_gemini_voice_secret,
    resolve_openai_voice_secret, resolve_realtime_gemini_secret, resolve_realtime_openai_secret,
};

pub fn router() -> Router<Arc<AgentRuntime>> {
    Router::new()
        .route("/api/voice/status", get(types::voice_status))
        .route(
            "/api/voice/transcribe",
            post(stt::transcribe_audio)
                .layer(DefaultBodyLimit::max(types::MAX_TRANSCRIBE_BODY_BYTES)),
        )
        .route("/api/voice/speak", post(tts::speak_text))
        .route(
            "/api/voice/mission-briefing",
            get(briefing::mission_voice_briefing),
        )
        .route(
            "/api/voice/realtime/session",
            post(realtime::create_realtime_session),
        )
        .route(
            "/api/voice/realtime/tool-call",
            post(realtime::realtime_tool_call),
        )
}
