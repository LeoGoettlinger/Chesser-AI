//! Arena: batch matches between any combination of AI / Bot / LLM players,
//! with JSONL telemetry and PGN export.

use crate::bot::ChessPlayer;
use crate::llm::{LlmProvider, LlmRequest};
use crate::resilience::{ResilienceConfig, ResilienceStats, ResilientClient};
use crate::rules::{Game, GameState, PlayerColor};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

/// Configuration for an arena match.
#[derive(Debug, Clone)]
pub struct ArenaConfig {
    /// Number of games to play.
    pub num_games: usize,
    /// Color assignment strategy.
    pub color_switch: bool,
    /// Max plies per game (safety limit).
    pub max_plies: usize,
    /// Fallback on invalid LLM move: "random" or "forfeit".
    pub invalid_move_fallback: String,
    /// Rules mode for the white player.
    pub white_rules_mode: crate::rules::RulesMode,
    /// Rules mode for the black player.
    pub black_rules_mode: crate::rules::RulesMode,
}

impl Default for ArenaConfig {
    fn default() -> Self {
        ArenaConfig {
            num_games: 1,
            color_switch: true,
            max_plies: 200,
            invalid_move_fallback: "random".to_string(),
            white_rules_mode: crate::rules::RulesMode::Standard,
            black_rules_mode: crate::rules::RulesMode::Standard,
        }
    }
}

/// Telemetry for a single move.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveTelemetry {
    pub ply: usize,
    pub player: String,
    pub color: String,
    pub uci: String,
    pub legal: bool,
    pub latency_ms: u64,
    pub error: Option<String>,
}

/// Telemetry for a single game.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameTelemetry {
    pub game_number: usize,
    pub white_player: String,
    pub black_player: String,
    pub result: String,
    pub ply_count: usize,
    pub moves: Vec<MoveTelemetry>,
    pub rate_limit_count: u64,
    pub invalid_move_count: u64,
}

/// Outcome of a match.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchOutcome {
    pub games: Vec<GameTelemetry>,
    pub total_plies: usize,
    pub total_rate_limits: u64,
    pub total_invalid_moves: u64,
}

impl MatchOutcome {
    /// Export all games as PGN.
    pub fn to_pgn_all(&self, games: &[Game]) -> String {
        games
            .iter()
            .map(|g| g.to_pgn())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Write telemetry as JSONL to a string.
    pub fn to_jsonl(&self) -> String {
        let mut out = String::new();
        for game in &self.games {
            let json = serde_json::to_string(&game).unwrap_or_default();
            out.push_str(&json);
            out.push('\n');
        }
        out
    }
}

/// An arena match between two players.
pub struct ArenaMatch {
    pub white: Box<dyn ChessPlayer>,
    pub black: Box<dyn ChessPlayer>,
    pub config: ArenaConfig,
}

impl ArenaMatch {
    pub fn new(
        white: Box<dyn ChessPlayer>,
        black: Box<dyn ChessPlayer>,
        config: ArenaConfig,
    ) -> Self {
        ArenaMatch {
            white,
            black,
            config,
        }
    }

    /// Run the match and return telemetry.
    pub async fn run(&self) -> Result<MatchOutcome, String> {
        let mut outcomes = Vec::new();

        for game_num in 1..=self.config.num_games {
            let (white_name, black_name) = if self.config.color_switch && game_num % 2 == 0 {
                (self.black.name().to_string(), self.white.name().to_string())
            } else {
                (self.white.name().to_string(), self.black.name().to_string())
            };

            let (white_player, black_player) = if self.config.color_switch && game_num % 2 == 0 {
                (
                    &*self.black as &dyn ChessPlayer,
                    &*self.white as &dyn ChessPlayer,
                )
            } else {
                (
                    &*self.white as &dyn ChessPlayer,
                    &*self.black as &dyn ChessPlayer,
                )
            };

            let telemetry = Self::play_game(
                game_num,
                &white_name,
                &black_name,
                white_player,
                black_player,
                &self.config,
            )
            .await;

            outcomes.push(telemetry);
        }

        let total_plies = outcomes.iter().map(|g| g.ply_count).sum();
        let total_rate_limits = outcomes.iter().map(|g| g.rate_limit_count).sum();
        let total_invalid = outcomes.iter().map(|g| g.invalid_move_count).sum();

        Ok(MatchOutcome {
            games: outcomes,
            total_plies,
            total_rate_limits,
            total_invalid_moves: total_invalid,
        })
    }

    async fn play_game(
        game_num: usize,
        white_name: &str,
        black_name: &str,
        white: &dyn ChessPlayer,
        black: &dyn ChessPlayer,
        config: &ArenaConfig,
    ) -> GameTelemetry {
        let mut game = Game::new();
        let mut moves = Vec::new();
        let mut rate_limit_count = 0u64;
        let mut invalid_move_count = 0u64;

        let mut ply = 0;
        while ply < config.max_plies && !is_game_over_safe(&game) {
            let player = if game.turn() == PlayerColor::White {
                white
            } else {
                black
            };
            let color_str = game.turn().to_fen_char().to_string();
            let player_name = player.name().to_string();

            // Apply per-player rules mode before generating legal moves.
            game.set_rules_mode(if game.turn() == PlayerColor::White {
                config.white_rules_mode
            } else {
                config.black_rules_mode
            });

            let start = Instant::now();
            let result = player.choose_move(&game).await;
            let latency_ms = start.elapsed().as_millis() as u64;

            let (uci, legal, error) = match result {
                Ok(uci) => {
                    // In Free mode, accept any well-formed UCI move.
                    let legal = if game.rules_mode() == crate::rules::RulesMode::Free {
                        uci.len() >= 4
                    } else {
                        game.legal_moves().contains(&uci)
                    };
                    if legal {
                        (uci.clone(), true, None)
                    } else {
                        invalid_move_count += 1;
                        let uci = handle_invalid_move(&game, &config.invalid_move_fallback);
                        (uci, false, Some("invalid move".to_string()))
                    }
                }
                Err(e) => {
                    invalid_move_count += 1;
                    rate_limit_count += 1;
                    let uci = handle_invalid_move(&game, &config.invalid_move_fallback);
                    (uci, false, Some(e.to_string()))
                }
            };

            moves.push(MoveTelemetry {
                ply,
                player: player_name,
                color: color_str,
                uci: uci.clone(),
                legal,
                latency_ms,
                error,
            });

            if !uci.is_empty() {
                if let Err(_e) = game.make_move(&uci) {
                    break;
                }
            } else {
                // Forfeit — game over.
                break;
            }

            ply += 1;
        }

        let result = match game.state() {
            GameState::Finished { winner } => {
                if winner == PlayerColor::White {
                    "1-0".to_string()
                } else {
                    "0-1".to_string()
                }
            }
            GameState::Draw => "1/2-1/2".to_string(),
            GameState::Playing => "*".to_string(),
        };

        GameTelemetry {
            game_number: game_num,
            white_player: white_name.to_string(),
            black_player: black_name.to_string(),
            result,
            ply_count: ply,
            moves,
            rate_limit_count,
            invalid_move_count,
        }
    }
}

/// Handle an invalid move: either pick a random legal move or forfeit.
fn handle_invalid_move(game: &Game, fallback: &str) -> String {
    match fallback {
        "forfeit" => String::new(),
        _ => {
            let moves = game.legal_moves();
            if moves.is_empty() {
                String::new()
            } else {
                let mut rng = rand::thread_rng();
                moves[rng.gen_range(0..moves.len())].clone()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LLM vs LLM arena
// ---------------------------------------------------------------------------

/// Shared state for an LLM arena player: wraps a resilient client.
struct LlmArenaPlayer {
    client: Arc<Mutex<ResilientClient>>,
    name: String,
}

#[async_trait::async_trait]
impl ChessPlayer for LlmArenaPlayer {
    fn name(&self) -> &str {
        &self.name
    }

    async fn choose_move(&self, game: &Game) -> Result<String, crate::bot::BotError> {
        let mut feedback = None;
        for _attempt in 0..3 {
            let req = LlmRequest {
                context: game.llm_context(),
                feedback: feedback.clone(),
                max_tokens: 20,
            };

            let mut client = self.client.lock().await;
            let result = client.request_move(&req).await;

            match result {
                Ok(mv) => {
                    let legal = if game.rules_mode() == crate::rules::RulesMode::Free {
                        mv.uci.len() >= 4
                    } else {
                        game.legal_moves().contains(&mv.uci)
                    };
                    if legal {
                        return Ok(mv.uci);
                    }
                    feedback = Some(format!(
                        "The move {} is not in the legal moves list. Choose from: {}",
                        mv.uci,
                        game.legal_moves().join(", ")
                    ));
                }
                Err(e) => {
                    return Err(crate::bot::BotError::Engine(e.to_string()));
                }
            }
        }

        // Fallback to random move.
        if game.rules_mode() == crate::rules::RulesMode::Free {
            // In Free mode, just hallucinate a random UCI move (from != to).
            let files = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'];
            let ranks = ['1', '2', '3', '4', '5', '6', '7', '8'];
            let mut rng = rand::thread_rng();
            let f1 = files[rng.gen_range(0..8)];
            let r1 = ranks[rng.gen_range(0..8)];
            let (f2, r2) = loop {
                let f = files[rng.gen_range(0..8)];
                let r = ranks[rng.gen_range(0..8)];
                if f != f1 || r != r1 {
                    break (f, r);
                }
            };
            return Ok(format!("{f1}{r1}{f2}{r2}"));
        }
        let moves = game.legal_moves();
        if moves.is_empty() {
            return Err(crate::bot::BotError::Engine("no legal moves".to_string()));
        }
        let mut rng = rand::thread_rng();
        Ok(moves[rng.gen_range(0..moves.len())].clone())
    }
}

/// Run an LLM vs LLM arena match with resilience.
pub async fn run_llm_arena(
    white_provider: Box<dyn LlmProvider>,
    black_provider: Box<dyn LlmProvider>,
    config: ArenaConfig,
    resilience: ResilienceConfig,
) -> Result<MatchOutcome, String> {
    let white_client = Arc::new(Mutex::new(ResilientClient::new(
        white_provider,
        resilience.clone(),
    )));
    let black_client = Arc::new(Mutex::new(ResilientClient::new(black_provider, resilience)));

    let white_name = white_client.lock().await.model_name().to_string();
    let black_name = black_client.lock().await.model_name().to_string();

    let match_runner = ArenaMatch::new(
        Box::new(LlmArenaPlayer {
            client: white_client,
            name: white_name.clone(),
        }),
        Box::new(LlmArenaPlayer {
            client: black_client,
            name: black_name.clone(),
        }),
        config,
    );

    match_runner.run().await
}

/// Get resilience stats from an LLM arena run.
pub fn get_resilience_stats(client: &ResilientClient) -> &ResilienceStats {
    client.stats()
}

/// Safe game-over check that doesn't panic in Free mode (where the king
/// may be in an illegal position).
fn is_game_over_safe(game: &Game) -> bool {
    if game.rules_mode() == crate::rules::RulesMode::Free {
        // In Free mode, the game never ends by standard chess rules —
        // we just rely on the ply limit.
        false
    } else {
        game.is_game_over()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::{MaterialBot, RandomBot};
    use crate::rules::RulesMode;

    #[test]
    fn test_arena_config_default() {
        let cfg = ArenaConfig::default();
        assert_eq!(cfg.num_games, 1);
        assert!(cfg.color_switch);
        assert_eq!(cfg.max_plies, 200);
        assert_eq!(cfg.invalid_move_fallback, "random");
        assert_eq!(cfg.white_rules_mode, RulesMode::Standard);
        assert_eq!(cfg.black_rules_mode, RulesMode::Standard);
    }

    #[test]
    fn test_arena_config_custom_rules_modes() {
        let cfg = ArenaConfig {
            num_games: 5,
            color_switch: false,
            max_plies: 100,
            invalid_move_fallback: "forfeit".to_string(),
            white_rules_mode: RulesMode::Free,
            black_rules_mode: RulesMode::Standard,
        };
        assert_eq!(cfg.num_games, 5);
        assert!(!cfg.color_switch);
        assert_eq!(cfg.white_rules_mode, RulesMode::Free);
        assert_eq!(cfg.black_rules_mode, RulesMode::Standard);
    }

    #[tokio::test]
    async fn test_arena_match_random_vs_random() {
        let white = Box::new(RandomBot::new());
        let black = Box::new(RandomBot::new());
        let config = ArenaConfig {
            num_games: 1,
            max_plies: 10,
            ..ArenaConfig::default()
        };
        let m = ArenaMatch::new(white, black, config);
        let outcome = m.run().await.unwrap();
        assert_eq!(outcome.games.len(), 1);
        assert!(outcome.total_plies > 0);
    }

    #[tokio::test]
    async fn test_arena_match_with_free_mode_white() {
        let white = Box::new(RandomBot::with_name("FreeBot"));
        let black = Box::new(RandomBot::with_name("StdBot"));
        let config = ArenaConfig {
            num_games: 1,
            max_plies: 10,
            white_rules_mode: RulesMode::Free,
            black_rules_mode: RulesMode::Standard,
            ..ArenaConfig::default()
        };
        let m = ArenaMatch::new(white, black, config);
        let outcome = m.run().await.unwrap();
        assert_eq!(outcome.games.len(), 1);
        // White plays in free mode, black in standard — game should still proceed
        assert!(outcome.total_plies > 0);
    }

    #[tokio::test]
    async fn test_arena_match_both_free_mode() {
        let white = Box::new(RandomBot::with_name("FreeW"));
        let black = Box::new(RandomBot::with_name("FreeB"));
        let config = ArenaConfig {
            num_games: 1,
            max_plies: 10,
            white_rules_mode: RulesMode::Free,
            black_rules_mode: RulesMode::Free,
            ..ArenaConfig::default()
        };
        let m = ArenaMatch::new(white, black, config);
        let outcome = m.run().await.unwrap();
        assert_eq!(outcome.games.len(), 1);
        assert!(outcome.total_plies > 0);
    }

    #[tokio::test]
    async fn test_arena_match_material_vs_random() {
        let white = Box::new(MaterialBot::new());
        let black = Box::new(RandomBot::new());
        let config = ArenaConfig {
            num_games: 2,
            max_plies: 20,
            ..ArenaConfig::default()
        };
        let m = ArenaMatch::new(white, black, config);
        let outcome = m.run().await.unwrap();
        assert_eq!(outcome.games.len(), 2);
        assert!(outcome.total_plies > 0);
    }

    #[tokio::test]
    async fn test_arena_telemetry_fields() {
        let white = Box::new(RandomBot::with_name("W"));
        let black = Box::new(RandomBot::with_name("B"));
        let config = ArenaConfig {
            num_games: 1,
            max_plies: 5,
            ..ArenaConfig::default()
        };
        let m = ArenaMatch::new(white, black, config);
        let outcome = m.run().await.unwrap();
        let game = &outcome.games[0];
        assert_eq!(game.white_player, "W");
        assert_eq!(game.black_player, "B");
        assert!(!game.moves.is_empty());
        // Each move telemetry should have valid fields
        for mv in &game.moves {
            assert!(!mv.uci.is_empty());
            assert!(mv.ply < 5);
        }
    }

    #[test]
    fn test_match_outcome_jsonl() {
        let outcome = MatchOutcome {
            games: vec![],
            total_plies: 0,
            total_rate_limits: 0,
            total_invalid_moves: 0,
        };
        let jsonl = outcome.to_jsonl();
        assert!(jsonl.is_empty());
    }
}
