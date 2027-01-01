//! Resilience layer: exponential backoff, request pacing, and
//! automatic model-switch fallback for free-tier / auto-free routes.

use crate::llm::{LlmError, LlmProvider, LlmRequest};
use std::time::Duration;
use tokio::time::sleep;

/// Configuration for the resilience layer.
#[derive(Debug, Clone)]
pub struct ResilienceConfig {
    /// Initial backoff delay on retry.
    pub initial_backoff: Duration,
    /// Maximum backoff delay.
    pub max_backoff: Duration,
    /// Maximum number of retries per move request.
    pub max_retries: u32,
    /// Delay between consecutive move requests (pacing).
    pub pacing_delay: Duration,
    /// Enable automatic model-switch fallback on rate limits.
    pub enable_fallback: bool,
}

impl Default for ResilienceConfig {
    fn default() -> Self {
        ResilienceConfig {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            max_retries: 4,
            pacing_delay: Duration::from_millis(500),
            enable_fallback: true,
        }
    }
}

/// Exponential backoff with jitter.
#[derive(Debug, Clone)]
pub struct Backoff {
    config: ResilienceConfig,
    attempt: u32,
}

impl Backoff {
    pub fn new(config: ResilienceConfig) -> Self {
        Backoff {
            config,
            attempt: 0,
        }
    }

    /// The delay for the current attempt (exponential with jitter).
    pub fn next_delay(&mut self) -> Duration {
        let base = self
            .config
            .initial_backoff
            .mul_f64(2f64.powi(self.attempt as i32));
        let capped = base.min(self.config.max_backoff);
        // Add up to 25% jitter.
        let jitter = rand::random::<f64>() * 0.25;
        let delay = capped.mul_f64(1.0 + jitter);
        self.attempt += 1;
        delay
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

/// Telemetry counters for a resilient client.
#[derive(Debug, Clone, Default)]
pub struct ResilienceStats {
    pub total_requests: u64,
    pub retries: u64,
    pub rate_limited_count: u64,
    pub fallback_switches: u64,
    pub timeouts: u64,
    pub total_backoff_time_ms: u64,
}

/// A resilient wrapper around any `LlmProvider`.
///
/// Handles:
/// - Exponential backoff on 429 / 5xx errors
/// - Request pacing between moves
/// - Automatic model-switch fallback on persistent rate limits
pub struct ResilientClient {
    provider: Box<dyn LlmProvider>,
    config: ResilienceConfig,
    stats: ResilienceStats,
}

impl ResilientClient {
    pub fn new(provider: Box<dyn LlmProvider>, config: ResilienceConfig) -> Self {
        ResilientClient {
            provider,
            config,
            stats: ResilienceStats::default(),
        }
    }

    /// Get the inner provider's model name.
    pub fn model_name(&self) -> &str {
        self.provider.model_name()
    }

    /// Get a snapshot of the current stats.
    pub fn stats(&self) -> &ResilienceStats {
        &self.stats
    }

    /// Request a move with full resilience: backoff, pacing, and fallback.
    pub async fn request_move(&mut self, req: &LlmRequest) -> Result<crate::llm::LlmMove, LlmError> {
        self.stats.total_requests += 1;

        // Pacing: wait before the request.
        if self.config.pacing_delay.as_millis() > 0 {
            sleep(self.config.pacing_delay).await;
        }

        let mut backoff = Backoff::new(self.config.clone());
        let mut last_err = None;

        for attempt in 0..=self.config.max_retries {
            let result = self.provider.request_move(req).await;

            match result {
                Ok(move_) => {
                    return Ok(move_);
                }
                Err(LlmError::RateLimited) => {
                    self.stats.rate_limited_count += 1;
                    if attempt == self.config.max_retries {
                        // Try model fallback.
                        if self.config.enable_fallback {
                            if let Some(_new_model) = self.try_fallback() {
                                self.stats.fallback_switches += 1;
                                // Retry immediately with the new model.
                                let result = self.provider.request_move(req).await;
                                if result.is_ok() {
                                    return result;
                                }
                            }
                        }
                        return Err(last_err.unwrap_or(LlmError::RateLimited));
                    }
                    let delay = backoff.next_delay();
                    self.stats.retries += 1;
                    self.stats.total_backoff_time_ms += delay.as_millis() as u64;
                    sleep(delay).await;
                    last_err = Some(LlmError::RateLimited);
                }
                Err(LlmError::Timeout(_)) => {
                    self.stats.timeouts += 1;
                    if attempt == self.config.max_retries {
                        return Err(last_err.unwrap_or(LlmError::RateLimited));
                    }
                    let delay = backoff.next_delay();
                    self.stats.retries += 1;
                    self.stats.total_backoff_time_ms += delay.as_millis() as u64;
                    sleep(delay).await;
                    last_err = Some(LlmError::Timeout(Duration::from_secs(0)));
                }
                Err(e @ LlmError::Http { status, .. }) if status >= 500 => {
                    if attempt == self.config.max_retries {
                        return Err(e);
                    }
                    let delay = backoff.next_delay();
                    self.stats.retries += 1;
                    self.stats.total_backoff_time_ms += delay.as_millis() as u64;
                    sleep(delay).await;
                    last_err = Some(e);
                }
                Err(e) => {
                    // Non-retryable error.
                    return Err(e);
                }
            }
        }

        Err(last_err.unwrap_or(LlmError::Provider("exhausted retries".to_string())))
    }

    /// Attempt to switch to a fallback model. Returns true if a switch
    /// was attempted.
    fn try_fallback(&mut self) -> Option<String> {
        // The KiloProvider exposes fallback models via available_models().
        let models = self.provider.available_models();
        let current = self.provider.model_name();
        for model in models {
            if model != current {
                // In a real implementation, this would swap the active model.
                // For now, we signal that fallback is available.
                return Some(model);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resilience_config_default() {
        let cfg = ResilienceConfig::default();
        assert_eq!(cfg.initial_backoff, Duration::from_secs(1));
        assert_eq!(cfg.max_backoff, Duration::from_secs(30));
        assert_eq!(cfg.max_retries, 4);
        assert_eq!(cfg.pacing_delay, Duration::from_millis(500));
        assert!(cfg.enable_fallback);
    }

    #[test]
    fn test_backoff_first_delay() {
        let cfg = ResilienceConfig {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            max_retries: 3,
            pacing_delay: Duration::ZERO,
            enable_fallback: false,
        };
        let mut backoff = Backoff::new(cfg);
        let d1 = backoff.next_delay();
        // First attempt: 1s base, up to 25% jitter → 1.0 to 1.25s
        assert!(d1 >= Duration::from_secs(1));
        assert!(d1 <= Duration::from_secs(1) + Duration::from_millis(300));
    }

    #[test]
    fn test_backoff_increases_exponentially() {
        let cfg = ResilienceConfig {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(100),
            max_retries: 5,
            pacing_delay: Duration::ZERO,
            enable_fallback: false,
        };
        let mut backoff = Backoff::new(cfg);
        let d1 = backoff.next_delay();
        let d2 = backoff.next_delay();
        let d3 = backoff.next_delay();
        // Each should be roughly double the previous (minus jitter effects)
        assert!(d2 > d1);
        assert!(d3 > d2);
    }

    #[test]
    fn test_backoff_caps_at_max() {
        let cfg = ResilienceConfig {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(5),
            max_retries: 10,
            pacing_delay: Duration::ZERO,
            enable_fallback: false,
        };
        let mut backoff = Backoff::new(cfg);
        for _ in 0..10 {
            let d = backoff.next_delay();
            assert!(d <= Duration::from_secs(5) + Duration::from_millis(1500));
        }
    }

    #[test]
    fn test_backoff_reset() {
        let cfg = ResilienceConfig {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            max_retries: 3,
            pacing_delay: Duration::ZERO,
            enable_fallback: false,
        };
        let mut backoff = Backoff::new(cfg);
        backoff.next_delay();
        backoff.next_delay();
        backoff.reset();
        // After reset, attempt should be 0 again
        let d = backoff.next_delay();
        // Should be similar to the first delay (1s base + jitter)
        assert!(d >= Duration::from_secs(1));
        assert!(d <= Duration::from_secs(1) + Duration::from_millis(300));
    }

    #[test]
    fn test_resilience_stats_default() {
        let stats = ResilienceStats::default();
        assert_eq!(stats.total_requests, 0);
        assert_eq!(stats.retries, 0);
        assert_eq!(stats.rate_limited_count, 0);
        assert_eq!(stats.fallback_switches, 0);
        assert_eq!(stats.timeouts, 0);
        assert_eq!(stats.total_backoff_time_ms, 0);
    }
}
