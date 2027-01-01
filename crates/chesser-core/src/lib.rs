//! Chesser-AI core library.
//!
//! Modular chess engine core: rules engine, LLM providers (Kilo Gateway
//! default, Ollama optional), resilience/backoff, local bots and arena
//! match orchestration.

pub mod rules;
pub mod llm;
pub mod resilience;
pub mod bot;
pub mod arena;

pub use rules::{Game, GameState, PlayerColor, RulesMode};
pub use llm::{LlmProvider, LlmMove, LlmRequest, LlmError, KiloProvider, OllamaProvider};
pub use resilience::{Backoff, ResilientClient, ResilienceConfig};
pub use bot::{ChessPlayer, RandomBot, MaterialBot, UciEngine, BotError};
pub use arena::{ArenaMatch, ArenaConfig, MatchOutcome, GameTelemetry, MoveTelemetry};

pub fn shakmaty_version() -> &'static str {
    "0.30.0"
}
