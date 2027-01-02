//! LLM provider abstraction and concrete providers.
//!
//! The `LlmProvider` trait defines how the engine talks to an LLM-based
//! chess engine. The default provider is the **Kilo Gateway**
//! (`https://api.kilo.ai/api/gateway`), which speaks the OpenAI-compatible
//! Chat Completions format. A local Ollama/LM Studio provider is also
//! available for offline / rate-limit-free testing.

use crate::rules::LlmContext;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Errors from the LLM layer.
#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("request failed: {0}")]
    Transport(String),
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("invalid response: {0}")]
    Parse(String),
    #[error("rate limited")]
    RateLimited,
    #[error("timeout after {0:?}")]
    Timeout(Duration),
    #[error("no model available")]
    NoModel,
    #[error("provider error: {0}")]
    Provider(String),
}

/// The move requested by the LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmMove {
    /// UCI move string, e.g. `e2e4`.
    pub uci: String,
}

/// A request to the LLM for a chess move.
#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub context: LlmContext,
    /// Feedback from a previous invalid-move attempt (empty for first try).
    pub feedback: Option<String>,
    /// Maximum tokens for the response.
    pub max_tokens: u32,
}

/// Trait for LLM-based chess engines.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Name of the model being used (for telemetry / display).
    fn model_name(&self) -> &str;

    /// Ask the LLM to choose a move. Must return a UCI move string.
    async fn request_move(&self, req: &LlmRequest) -> Result<LlmMove, LlmError>;

    /// Optionally list available free models (for arena selection).
    fn available_models(&self) -> Vec<String> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Kilo Gateway Provider (default)
// ---------------------------------------------------------------------------

/// Configuration for the Kilo Gateway provider.
#[derive(Debug, Clone)]
pub struct KiloConfig {
    /// Base URL — defaults to `https://api.kilo.ai/api/gateway`.
    pub base_url: String,
    /// API key from `KILO_API_KEY`.
    pub api_key: String,
    /// Default model — `kilo-auto/free` for auto-routing to free models.
    pub model: String,
    /// Request timeout.
    pub timeout: Duration,
}

impl Default for KiloConfig {
    fn default() -> Self {
        KiloConfig {
            base_url: "https://api.kilo.ai/api/gateway".to_string(),
            api_key: String::new(),
            model: "kilo-auto/free".to_string(),
            timeout: Duration::from_secs(60),
        }
    }
}

impl KiloConfig {
    /// Build from environment variables, with overrides.
    pub fn from_env() -> Self {
        let mut cfg = KiloConfig::default();
        if let Ok(key) = std::env::var("KILO_API_KEY") {
            cfg.api_key = key;
        }
        if let Ok(url) = std::env::var("KILO_BASE_URL") {
            cfg.base_url = url;
        }
        if let Ok(model) = std::env::var("KILO_MODEL") {
            cfg.model = model;
        }
        if let Ok(secs) = std::env::var("KILO_TIMEOUT_SECS") {
            if let Ok(s) = secs.parse::<u64>() {
                cfg.timeout = Duration::from_secs(s);
            }
        }
        cfg
    }
}

/// LLM provider backed by the Kilo Gateway (OpenAI-compatible Chat Completions).
pub struct KiloProvider {
    config: KiloConfig,
    client: reqwest::Client,
    /// Alternate models to try on rate-limit fallback.
    fallback_models: Vec<String>,
}

impl KiloProvider {
    pub fn new(config: KiloConfig) -> Self {
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let fallback = vec![
            "kilo-auto/free".to_string(),
            "meta-llama/llama-3.3-70b-instruct".to_string(),
            "mistralai/mistral-large-instruct".to_string(),
        ];

        KiloProvider {
            config,
            client,
            fallback_models: fallback,
        }
    }

    /// Get the list of fallback models for rate-limit switching.
    pub fn fallback_models(&self) -> &[String] {
        &self.fallback_models
    }

    /// Try a specific model (for arena color switching).
    pub fn with_model(mut self, model: &str) -> Self {
        self.config.model = model.to_string();
        self
    }

    async fn call_model(&self, model: &str, system: &str, user: &str) -> Result<String, LlmError> {
        let url = format!(
            "{}/v1/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );

        let body = serde_json::json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user}
            ],
            "temperature": 0.0,
            "max_tokens": 20,
        });

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.config.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout(self.config.timeout)
                } else {
                    LlmError::Transport(e.to_string())
                }
            })?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();

        if status == 429 {
            return Err(LlmError::RateLimited);
        }
        if !status.is_success() {
            return Err(LlmError::Http {
                status: status.as_u16(),
                body: text,
            });
        }

        let json: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(format!("JSON parse: {e}")))?;

        let content = json
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .ok_or_else(|| LlmError::Parse("missing choices[0].message.content".to_string()))?;

        Ok(content.to_string())
    }

    /// Parse the LLM response and extract a UCI move.
    fn parse_move(content: &str) -> Result<LlmMove, LlmError> {
        // Try to extract {"uci":"..."} from the response.
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(content) {
            if let Some(uci) = v.get("uci").and_then(|u| u.as_str()) {
                return Ok(LlmMove {
                    uci: uci.to_string(),
                });
            }
        }
        // Fallback: regex-like extraction of a UCI pattern (e.g. e2e4).
        let chars: Vec<char> = content.chars().collect();
        for i in 0..chars.len().saturating_sub(4) {
            let slice: String = chars[i..i + 5].iter().collect();
            if slice.len() == 5
                && slice.as_bytes()[0].is_ascii_lowercase()
                && slice.as_bytes()[1].is_ascii_digit()
                && slice.as_bytes()[2].is_ascii_lowercase()
                && slice.as_bytes()[3].is_ascii_digit()
            {
                // Handle promotion suffix (e7e8q).
                let mut uci = slice.clone();
                if chars.len() > i + 5 {
                    let next = chars[i + 5];
                    if "qrbn".contains(next) {
                        uci.push(next);
                    }
                }
                return Ok(LlmMove { uci });
            }
        }
        Err(LlmError::Parse(format!(
            "could not extract UCI move from: {content}"
        )))
    }
}

#[async_trait]
impl LlmProvider for KiloProvider {
    fn model_name(&self) -> &str {
        &self.config.model
    }

    fn available_models(&self) -> Vec<String> {
        self.fallback_models.clone()
    }

    async fn request_move(&self, req: &LlmRequest) -> Result<LlmMove, LlmError> {
        if self.config.api_key.is_empty() {
            return Err(LlmError::Provider("KILO_API_KEY not set".to_string()));
        }

        let is_free = req.context.legal_moves.is_empty();
        let system = if is_free {
            "You are a chess engine in Free mode. There are no movement rules — \
             you can hallucinate any well-formed UCI move (e.g. e2e4, a1h8, z9z9). \
             Respond ONLY with a JSON object {\"uci\":\"e2e4\"} containing the UCI move. \
             No explanation."
        } else {
            "You are a chess engine. Given a FEN position, legal moves, and \
             move history, choose the best move. Respond ONLY with a JSON object \
             {\"uci\":\"e2e4\"} containing the UCI move. No explanation."
        };

        let mut user = if is_free {
            format!(
                "FEN: {}\nFree mode — no legal-move list. Move history: {}\nChoose any UCI move.",
                req.context.fen,
                req.context.move_history.join(" ")
            )
        } else {
            format!(
                "FEN: {}\nLegal moves: {}\nMove history: {}\nChoose a move.",
                req.context.fen,
                req.context.legal_moves.join(", "),
                req.context.move_history.join(" ")
            )
        };
        if let Some(fb) = &req.feedback {
            user.push_str(&format!("\nNote: {fb}. Choose a different move."));
        }

        let content = self.call_model(&self.config.model, system, &user).await?;
        Self::parse_move(&content)
    }
}

// ---------------------------------------------------------------------------
// Ollama / LM Studio Provider (local, offline)
// ---------------------------------------------------------------------------

/// Configuration for a local Ollama / LM Studio provider.
#[derive(Debug, Clone)]
pub struct OllamaConfig {
    /// Base URL — defaults to `http://localhost:11434` (Ollama).
    pub base_url: String,
    /// Model name — defaults to `llama3.1`.
    pub model: String,
    pub timeout: Duration,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        OllamaConfig {
            base_url: "http://localhost:11434".to_string(),
            model: "llama3.1".to_string(),
            timeout: Duration::from_secs(120),
        }
    }
}

impl OllamaConfig {
    pub fn from_env() -> Self {
        let mut cfg = OllamaConfig::default();
        if let Ok(url) = std::env::var("OLLAMA_BASE_URL") {
            cfg.base_url = url;
        }
        if let Ok(model) = std::env::var("OLLAMA_MODEL") {
            cfg.model = model;
        }
        cfg
    }
}

/// LLM provider backed by a local Ollama or LM Studio instance.
pub struct OllamaProvider {
    config: OllamaConfig,
    client: reqwest::Client,
}

impl OllamaProvider {
    pub fn new(config: OllamaConfig) -> Self {
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        OllamaProvider { config, client }
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn model_name(&self) -> &str {
        &self.config.model
    }

    async fn request_move(&self, req: &LlmRequest) -> Result<LlmMove, LlmError> {
        let url = format!(
            "{}/api/generate",
            self.config.base_url.trim_end_matches('/')
        );

        let is_free = req.context.legal_moves.is_empty();
        let system = if is_free {
            "You are a chess engine in Free mode. There are no movement rules — \
             you can hallucinate any well-formed UCI move (e.g. e2e4, a1h8, z9z9). \
             Respond ONLY with a JSON object {\"uci\":\"e2e4\"} containing the UCI move. \
             No explanation."
        } else {
            "You are a chess engine. Given a FEN position, legal moves, and \
             move history, choose the best move. Respond ONLY with a JSON object \
             {\"uci\":\"e2e4\"} containing the UCI move. No explanation."
        };

        let mut user = if is_free {
            format!(
                "FEN: {}\nFree mode — no legal-move list. Move history: {}\nChoose any UCI move.",
                req.context.fen,
                req.context.move_history.join(" ")
            )
        } else {
            format!(
                "FEN: {}\nLegal moves: {}\nMove history: {}\nChoose a move.",
                req.context.fen,
                req.context.legal_moves.join(", "),
                req.context.move_history.join(" ")
            )
        };
        if let Some(fb) = &req.feedback {
            user.push_str(&format!("\nNote: {fb}. Choose a different move."));
        }

        let body = serde_json::json!({
            "model": self.config.model,
            "prompt": format!("{system}\n\n{user}"),
            "stream": false,
            "options": {"temperature": 0.0},
        });

        let resp = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout(self.config.timeout)
                } else {
                    LlmError::Transport(e.to_string())
                }
            })?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();

        if !status.is_success() {
            return Err(LlmError::Http {
                status: status.as_u16(),
                body: text,
            });
        }

        let json: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(format!("JSON parse: {e}")))?;

        let content = json
            .get("response")
            .and_then(|c| c.as_str())
            .ok_or_else(|| LlmError::Parse("missing response field".to_string()))?;

        KiloProvider::parse_move(content)
    }
}
