//! Chesser-AI core library.
//!
//! Modular chess engine core: rules engine, LLM providers (Kilo Gateway
//! default, Ollama optional), resilience/backoff, local bots and arena
//! match orchestration.

pub mod arena;
pub mod bot;
pub mod llm;
pub mod resilience;
pub mod rules;

pub use arena::{ArenaConfig, ArenaMatch, GameTelemetry, MatchOutcome, MoveTelemetry};
pub use bot::{BotError, ChessPlayer, MaterialBot, RandomBot, UciEngine};
pub use llm::{KiloProvider, LlmError, LlmMove, LlmProvider, LlmRequest, OllamaProvider};
pub use resilience::{Backoff, ResilienceConfig, ResilientClient};
pub use rules::{Game, GameState, PlayerColor, RulesMode};

pub fn shakmaty_version() -> &'static str {
    "0.30.0"
}
