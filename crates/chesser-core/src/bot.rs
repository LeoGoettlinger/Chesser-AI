//! Bot layer: local chess engines that don't require an LLM.
//!
//! The `ChessPlayer` trait is the common abstraction for any entity that
//! can produce a move from a game position. LLM providers implement it via
//! the `LlmProvider` trait, and local bots (Random, Material, UCI engine)
//! implement it directly.

use crate::rules::Game;
use async_trait::async_trait;
use rand::Rng;
use shakmaty::{uci::UciMove, CastlingMode, Role, Chess, Move, Position};
use std::str::FromStr;

/// Errors from the bot layer.
#[derive(Debug, thiserror::Error)]
pub enum BotError {
    #[error("engine error: {0}")]
    Engine(String),
    #[error("timeout")]
    Timeout,
}

impl From<std::io::Error> for BotError {
    fn from(e: std::io::Error) -> Self {
        BotError::Engine(e.to_string())
    }
}

/// A chess player — anything that can produce a UCI move from a game.
#[async_trait]
pub trait ChessPlayer: Send + Sync {
    /// Display name for the player.
    fn name(&self) -> &str;

    /// Choose a move from the current game state. Must return a UCI string.
    async fn choose_move(&self, game: &Game) -> Result<String, BotError>;
}

/// Convert a `shakmaty::Move` to a UCI string.
fn move_to_uci(m: Move) -> String {
    UciMove::from_move(m, CastlingMode::Chess960).to_string()
}

/// Generate a random well-formed UCI move for Free mode.
/// Since Free mode has no legal-move list, bots just hallucinate a move
/// the same way a human would typing from a chat window.
fn random_free_uci() -> String {
    let mut rng = rand::thread_rng();
    let files = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'];
    let ranks = ['1', '2', '3', '4', '5', '6', '7', '8'];
    let f1 = files[rng.gen_range(0..8)];
    let r1 = ranks[rng.gen_range(0..8)];
    let (f2, r2) = loop {
        let f = files[rng.gen_range(0..8)];
        let r = ranks[rng.gen_range(0..8)];
        if f != f1 || r != r1 {
            break (f, r);
        }
    };
    format!("{f1}{r1}{f2}{r2}")
}

// ---------------------------------------------------------------------------
// Random Bot
// ---------------------------------------------------------------------------

/// A bot that picks a random legal move.
pub struct RandomBot {
    name: String,
}

impl RandomBot {
    pub fn new() -> Self {
        RandomBot {
            name: "Random".to_string(),
        }
    }

    pub fn with_name(name: &str) -> Self {
        RandomBot {
            name: name.to_string(),
        }
    }
}

impl Default for RandomBot {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ChessPlayer for RandomBot {
    fn name(&self) -> &str {
        &self.name
    }

    async fn choose_move(&self, game: &Game) -> Result<String, BotError> {
        // In Free mode there is no legal-move list — hallucinate a random UCI move.
        if game.rules_mode() == crate::rules::RulesMode::Free {
            return Ok(random_free_uci());
        }
        let moves = game.legal_moves();
        if moves.is_empty() {
            return Err(BotError::Engine("no legal moves".to_string()));
        }
        let mut rng = rand::thread_rng();
        Ok(moves[rng.gen_range(0..moves.len())].clone())
    }
}

// ---------------------------------------------------------------------------
// Material Bot
// ---------------------------------------------------------------------------

/// A simple bot that evaluates material and prefers captures and promotions.
/// Not a strong player, but deterministic and useful for testing.
pub struct MaterialBot {
    name: String,
}

impl MaterialBot {
    pub fn new() -> Self {
        MaterialBot {
            name: "Material".to_string(),
        }
    }

    pub fn with_name(name: &str) -> Self {
        MaterialBot {
            name: name.to_string(),
        }
    }
}

impl Default for MaterialBot {
    fn default() -> Self {
        Self::new()
    }
}

/// Material values for pieces.
fn piece_value(role: Role) -> i32 {
    match role {
        Role::King => 0,
        Role::Queen => 900,
        Role::Rook => 500,
        Role::Bishop => 330,
        Role::Knight => 320,
        Role::Pawn => 100,
    }
}

#[async_trait]
impl ChessPlayer for MaterialBot {
    fn name(&self) -> &str {
        &self.name
    }

    async fn choose_move(&self, game: &Game) -> Result<String, BotError> {
        // In Free mode there is no legal-move list — hallucinate a random UCI move.
        if game.rules_mode() == crate::rules::RulesMode::Free {
            return Ok(random_free_uci());
        }

        let moves = game.legal_moves();
        if moves.is_empty() {
            return Err(BotError::Engine("no legal moves".to_string()));
        }

        let pos = game.position();
        let legal = pos.legal_moves();

        let mut best_move = moves[0].clone();
        let mut best_score = i32::MIN;

        for mv in &legal {
            let score = material_gain(pos, *mv);
            if score > best_score {
                best_score = score;
                best_move = move_to_uci(*mv);
            }
        }

        Ok(best_move)
    }
}

/// Estimate material gain from a move (captures + promotions + piece gains).
fn material_gain(pos: &Chess, mv: Move) -> i32 {
    // If it's a capture, estimate the captured piece value.
    if let Move::Normal { to, .. } = mv {
        if let Some(captured) = pos.board().piece_at(to) {
            return piece_value(captured.role) + 10; // small bonus for captures
        }
    }
    // Promotion bonus.
    if mv.is_promotion() {
        return 500;
    }
    0
}

// ---------------------------------------------------------------------------
// UCI Engine (Stockfish, etc.)
// ---------------------------------------------------------------------------

/// Configuration for a UCI engine subprocess.
#[derive(Debug, Clone)]
pub struct UciConfig {
    /// Path to the engine binary (e.g. `/usr/games/stockfish`).
    pub path: String,
    /// Skill level (0-20 for Stockfish). 0 = default.
    pub skill_level: u8,
    /// Move time in milliseconds. 0 = use skill level.
    pub move_time_ms: u64,
    /// TCP port for the engine (for remote engines). 0 = spawn local process.
    pub tcp_port: u16,
    /// TCP host for remote engines.
    pub tcp_host: String,
}

impl Default for UciConfig {
    fn default() -> Self {
        UciConfig {
            path: "stockfish".to_string(),
            skill_level: 0,
            move_time_ms: 1000,
            tcp_port: 0,
            tcp_host: "127.0.0.1".to_string(),
        }
    }
}

/// A chess player backed by a UCI engine subprocess (e.g. Stockfish).
pub struct UciEngine {
    config: UciConfig,
    name: String,
}

impl UciEngine {
    pub fn new(config: UciConfig) -> Self {
        let name = format!("UCI({})", config.path);
        UciEngine { config, name }
    }

    pub fn with_name(config: UciConfig, name: &str) -> Self {
        UciEngine {
            config,
            name: name.to_string(),
        }
    }

    /// Query a UCI engine over TCP.
    async fn query_tcp(config: &UciConfig, game: &Game) -> Result<String, BotError> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpStream;

        let stream = TcpStream::connect((config.tcp_host.as_str(), config.tcp_port))
            .await
            .map_err(|e| BotError::Engine(format!("connect: {e}")))?;

        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);

        async fn send(
            writer: &mut tokio::net::tcp::OwnedWriteHalf,
            cmd: &str,
        ) -> Result<(), BotError> {
            use tokio::io::AsyncWriteExt;
            writer
                .write_all(format!("{cmd}\n").as_bytes())
                .await
                .map_err(|e| BotError::Engine(e.to_string()))
        }

        send(&mut writer, "uci").await?;
        let mut line = String::new();
        loop {
            line.clear();
            reader.read_line(&mut line).await.unwrap_or(0);
            if line.trim() == "uciok" {
                break;
            }
        }

        send(&mut writer, "isready").await?;
        line.clear();
        loop {
            line.clear();
            reader.read_line(&mut line).await.unwrap_or(0);
            if line.trim() == "readyok" {
                break;
            }
        }

        send(&mut writer, &format!("position fen {}", game.fen())).await?;
        if config.move_time_ms > 0 {
            send(&mut writer, &format!("go movetime {}", config.move_time_ms)).await?;
        } else {
            send(&mut writer, "go").await?;
        }

        let mut best_move: Option<String> = None;
        loop {
            line.clear();
            reader.read_line(&mut line).await.unwrap_or(0);
            let trimmed = line.trim();
            if trimmed.starts_with("bestmove") {
                best_move = Some(trimmed.split_whitespace().nth(1).unwrap_or("").to_string());
                break;
            }
        }

        let best_move = best_move.unwrap_or_default();
        if best_move.is_empty() || best_move == "(none)" {
            return Err(BotError::Engine("no move from engine".to_string()));
        }
        Ok(best_move)
    }
}

#[async_trait]
impl ChessPlayer for UciEngine {
    fn name(&self) -> &str {
        &self.name
    }

    async fn choose_move(&self, game: &Game) -> Result<String, BotError> {
        use std::io::{BufRead, BufReader, Write};

        if self.config.tcp_port > 0 {
            return Self::query_tcp(&self.config, game).await;
        }

        // Spawn local engine process.
        let mut child = std::process::Command::new(&self.config.path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| BotError::Engine(format!("spawn {}: {e}", self.config.path)))?;

        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);

        fn send(stdin: &mut impl std::io::Write, cmd: &str) -> std::io::Result<()> {
            writeln!(stdin, "{cmd}")?;
            stdin.flush()
        }

        // Initialize.
        send(&mut stdin, "uci")?;
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return Err(BotError::Engine("engine closed".to_string()));
            }
            if line.trim() == "uciok" {
                break;
            }
        }

        send(&mut stdin, "isready")?;
        line.clear();
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap_or(0);
            if line.trim() == "readyok" {
                break;
            }
        }

        if self.config.skill_level > 0 {
            let _ = send(&mut stdin, &format!("setoption name Skill Level value {}", self.config.skill_level));
        }

        // Send the position and go.
        send(&mut stdin, &format!("position fen {}", game.fen()))?;
        if self.config.move_time_ms > 0 {
            send(&mut stdin, &format!("go movetime {}", self.config.move_time_ms))?;
        } else {
            send(&mut stdin, "go")?;
        }

        // Read until "bestmove".
        let mut best_move = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.starts_with("bestmove") {
                best_move = trimmed
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                break;
            }
        }

        let _ = child.kill();

        if best_move.is_empty() || best_move == "(none)" {
            return Err(BotError::Engine("no move from engine".to_string()));
        }

        Ok(best_move)
    }
}

/// Convenience: parse a UCI move from a string into a `shakmaty::Move`.
/// Requires a position to validate — callers should use `Game::make_move`.
pub fn parse_uci(s: &str) -> Result<Move, BotError> {
    let um = UciMove::from_str(s).map_err(|e| BotError::Engine(format!("bad UCI: {e}")))?;
    // Without a position we can't convert to a Move; return error.
    Err(BotError::Engine(format!("no position to convert {um}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Game, RulesMode};

    // --- RandomBot ---

    #[tokio::test]
    async fn test_random_bot_name() {
        let bot = RandomBot::new();
        assert_eq!(bot.name(), "Random");
    }

    #[tokio::test]
    async fn test_random_bot_with_name() {
        let bot = RandomBot::with_name("MyBot");
        assert_eq!(bot.name(), "MyBot");
    }

    #[tokio::test]
    async fn test_random_bot_returns_legal_move() {
        let bot = RandomBot::new();
        let game = Game::new();
        let moves = game.legal_moves();
        let mv = bot.choose_move(&game).await.unwrap();
        assert!(moves.contains(&mv));
    }

    #[tokio::test]
    async fn test_random_bot_hallucinates_in_free_mode() {
        let bot = RandomBot::new();
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        // In Free mode there is no legal-move list — the bot returns a
        // well-formed UCI move that the game will accept.
        let mv = bot.choose_move(&game).await.unwrap();
        assert!(mv.len() >= 4);
        // The move should be accepted by the game.
        assert!(game.make_move(&mv).is_ok());
    }

    // --- MaterialBot ---

    #[tokio::test]
    async fn test_material_bot_name() {
        let bot = MaterialBot::new();
        assert_eq!(bot.name(), "Material");
    }

    #[tokio::test]
    async fn test_material_bot_returns_legal_move() {
        let bot = MaterialBot::new();
        let game = Game::new();
        let moves = game.legal_moves();
        let mv = bot.choose_move(&game).await.unwrap();
        assert!(moves.contains(&mv));
    }

    #[tokio::test]
    async fn test_material_bot_prefers_capture() {
        // Set up a position where a capture is available
        let mut game = Game::from_fen(
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1",
        ).unwrap();
        // 1. e4 d5 2. exd5 — white captures a pawn
        game.make_move("e2e4").unwrap();
        game.make_move("d7d5").unwrap();
        let bot = MaterialBot::new();
        let mv = bot.choose_move(&game).await.unwrap();
        assert_eq!(mv, "e4d5"); // should capture the d5 pawn
    }

    #[tokio::test]
    async fn test_material_bot_hallucinates_in_free_mode() {
        let bot = MaterialBot::new();
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        // In Free mode the bot hallucinates a random UCI move.
        let mv = bot.choose_move(&game).await.unwrap();
        assert!(mv.len() >= 4);
        assert!(game.make_move(&mv).is_ok());
    }

    // --- piece_value ---

    #[test]
    fn test_piece_value() {
        assert_eq!(piece_value(Role::King), 0);
        assert_eq!(piece_value(Role::Queen), 900);
        assert_eq!(piece_value(Role::Rook), 500);
        assert_eq!(piece_value(Role::Bishop), 330);
        assert_eq!(piece_value(Role::Knight), 320);
        assert_eq!(piece_value(Role::Pawn), 100);
    }

    // --- Error ---

    #[test]
    fn test_bot_error_display() {
        let e = BotError::Engine("test".to_string());
        assert_eq!(e.to_string(), "engine error: test");
        let e = BotError::Timeout;
        assert_eq!(e.to_string(), "timeout");
    }

    #[test]
    fn test_bot_error_from_io() {
        let io_err = std::io::Error::new(std::io::ErrorKind::Other, "io test");
        let bot_err: BotError = io_err.into();
        assert!(matches!(bot_err, BotError::Engine(_)));
    }

    // --- move_to_uci ---

    #[test]
    fn test_move_to_uci() {
        use shakmaty::Position;
        use shakmaty::uci::UciMove;
        let game = Game::new();
        let moves = game.position().legal_moves();
        for m in moves.iter().take(5) {
            let uci = move_to_uci(*m);
            assert_eq!(uci.len(), 4);
            // Should be a valid UCI string
            assert!(UciMove::from_str(&uci).is_ok());
        }
    }
}
