//! Chess rules engine — single source of truth for legality, FEN/PGN,
//! and draw detection. Built on top of `shakmaty` 0.30.0.

use serde::{Deserialize, Serialize};
use shakmaty::{
    fen::Fen, san::San, uci::UciMove, zobrist::Zobrist64, CastlingMode, Chess, EnPassantMode,
    FromSetup, Move, MoveList, PlayError, Position,
};
use std::str::FromStr;

/// Which side a player controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayerColor {
    White,
    Black,
}

impl PlayerColor {
    pub fn other(&self) -> PlayerColor {
        match self {
            PlayerColor::White => PlayerColor::Black,
            PlayerColor::Black => PlayerColor::White,
        }
    }

    pub fn to_fen_char(&self) -> char {
        match self {
            PlayerColor::White => 'w',
            PlayerColor::Black => 'b',
        }
    }

    pub fn from_fen_char(c: char) -> Option<PlayerColor> {
        match c {
            'w' => Some(PlayerColor::White),
            'b' => Some(PlayerColor::Black),
            _ => None,
        }
    }
}

/// Whether chess movement rules are enforced or disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RulesMode {
    /// Standard chess rules: only legal moves are allowed.
    #[default]
    Standard,
    /// Free mode: pieces can move anywhere; no legality checking.
    Free,
}

/// The current state of a chess game.
#[derive(Debug, Clone, PartialEq)]
pub enum GameState {
    /// Game is in progress.
    Playing,
    /// Game ended in a decisive result.
    Finished { winner: PlayerColor },
    /// Game ended in a draw.
    Draw,
}

/// A chess game — the rules engine and move gate.
///
/// All move validation flows through this struct: every move proposed by
/// a player (AI or bot) is checked against `legal_moves()` before being
/// applied. This is the single source of truth for game state.
#[derive(Debug, Clone)]
pub struct Game {
    position: Chess,
    move_history: Vec<Move>,
    /// FEN strings at each ply (for LLM context and PGN export).
    ply_fens: Vec<String>,
    /// Zobrist hashes for repetition detection.
    repetition_hashes: Vec<Zobrist64>,
    fifty_move_counter: u32,
    last_en_passant: Option<u64>,
    /// Current rules mode (standard or free).
    pub rules_mode: RulesMode,
}

impl Default for Game {
    fn default() -> Self {
        Self::new()
    }
}

impl Game {
    /// Create a new game from the standard starting position.
    pub fn new() -> Self {
        let start = Chess::from_setup(shakmaty::Setup::default(), CastlingMode::Chess960)
            .expect("standard start position is valid");
        let fen = Fen::from_position(&start, EnPassantMode::Legal);
        let hash = start.zobrist_hash::<Zobrist64>(EnPassantMode::Legal);
        Game {
            position: start,
            move_history: Vec::new(),
            ply_fens: vec![fen.to_string()],
            repetition_hashes: vec![hash],
            fifty_move_counter: 0,
            last_en_passant: None,
            rules_mode: RulesMode::Standard,
        }
    }

    /// Create a game from a FEN string.
    pub fn from_fen(fen_str: &str) -> Result<Game, RulesError> {
        let fen = Fen::from_str(fen_str).map_err(|e| RulesError::InvalidFen(format!("{e}")))?;
        let position = fen
            .into_position::<Chess>(CastlingMode::Chess960)
            .map_err(|e| RulesError::InvalidFen(format!("{e}")))?;
        let ep = Fen::from_position(&position, EnPassantMode::Legal);
        let hash = position.zobrist_hash::<Zobrist64>(EnPassantMode::Legal);
        Ok(Game {
            position,
            move_history: Vec::new(),
            ply_fens: vec![ep.to_string()],
            repetition_hashes: vec![hash],
            fifty_move_counter: 0,
            last_en_passant: None,
            rules_mode: RulesMode::Standard,
        })
    }

    /// The current position.
    pub fn position(&self) -> &Chess {
        &self.position
    }

    /// Whose turn it is.
    pub fn turn(&self) -> PlayerColor {
        match self.position.turn() {
            shakmaty::Color::White => PlayerColor::White,
            shakmaty::Color::Black => PlayerColor::Black,
        }
    }

    /// Current FEN string.
    pub fn fen(&self) -> String {
        Fen::from_position(&self.position, EnPassantMode::Legal).to_string()
    }

    /// All legal moves in UCI format (e.g. `e2e4`, `e1g1`).
    /// In Standard mode this returns only legal chess moves.
    /// In Free mode there is no legal-move list — any well-formed UCI
    /// move is accepted, so this returns an empty vector.
    pub fn legal_moves(&self) -> Vec<String> {
        match self.rules_mode {
            RulesMode::Standard => {
                // A side with no king (possible in a mixed Free/Standard
                // game after a king capture) has no legal moves; calling
                // shakmaty's legal_moves() would panic without a king.
                if !self.has_king_to_move() {
                    return Vec::new();
                }
                self.position
                    .legal_moves()
                    .iter()
                    .map(|m| UciMove::from_move(*m, CastlingMode::Chess960).to_string())
                    .collect()
            }
            RulesMode::Free => Vec::new(),
        }
    }

    /// All legal moves as `shakmaty::Move` objects.
    /// In Free mode there is no legal-move list, so this returns an empty list.
    /// A Standard-mode side with no king also gets an empty list.
    pub fn legal_moves_raw(&self) -> MoveList {
        if self.rules_mode == RulesMode::Free || !self.has_king_to_move() {
            MoveList::new()
        } else {
            self.position.legal_moves()
        }
    }

    /// Generate all possible moves in Free mode.
    ///
    /// Free mode has no legal-move list — any well-formed UCI move is
    /// accepted at apply time. This function returns an empty vector.
    pub fn free_moves(&self) -> Vec<String> {
        Vec::new()
    }

    /// Apply a move given as a UCI string. Returns an error if the move
    /// is not legal.
    pub fn make_move(&mut self, uci: &str) -> Result<(), RulesError> {
        if self.rules_mode == RulesMode::Free {
            // In Free mode, accept any valid UCI move (from-to squares on the board).
            return self.make_free_move(uci);
        }

        let move_list = self.position.legal_moves();
        let um =
            UciMove::from_str(uci).map_err(|e| RulesError::InvalidMove(format!("bad UCI: {e}")))?;
        let mv = um
            .to_move(&self.position)
            .map_err(|_| RulesError::InvalidMove(format!("not legal: {uci}")))?;

        // Double-check the move is actually in the legal move list.
        if !move_list.contains(&mv) {
            return Err(RulesError::InvalidMove(format!("not legal: {uci}")));
        }

        self.apply_move(mv)
    }

    /// Apply a move in Free mode: any well-formed UCI move is accepted.
    ///
    /// Free mode has no legal-move list and no movement rules — the KI
    /// hallucinates freely, like typing moves manually from a chat window.
    /// The only check is that the UCI string parses as valid from-to
    /// squares. If a piece exists at the from-square, its role is used;
    /// if the square is empty, a new Queen is spawned there. King
    /// captures are allowed — the game relies on the ply limit, not
    /// standard game-over rules.
    fn make_free_move(&mut self, uci: &str) -> Result<(), RulesError> {
        // Parse from-to squares from the UCI string.
        let chars: Vec<char> = uci.chars().collect();
        if chars.len() < 4 {
            return Err(RulesError::InvalidMove(format!("bad UCI: {uci}")));
        }
        let file_from = shakmaty::File::from_char(chars[0])
            .ok_or_else(|| RulesError::InvalidMove(format!("bad UCI: {uci}")))?;
        let rank_from = shakmaty::Rank::from_char(chars[1])
            .ok_or_else(|| RulesError::InvalidMove(format!("bad UCI: {uci}")))?;
        let file_to = shakmaty::File::from_char(chars[2])
            .ok_or_else(|| RulesError::InvalidMove(format!("bad UCI: {uci}")))?;
        let rank_to = shakmaty::Rank::from_char(chars[3])
            .ok_or_else(|| RulesError::InvalidMove(format!("bad UCI: {uci}")))?;
        let from = shakmaty::Square::from_coords(file_from, rank_from);
        let to = shakmaty::Square::from_coords(file_to, rank_to);

        // Determine the piece role. If a piece exists at the from-square,
        // use its role; otherwise spawn a new Queen there.
        let existing = self.position.board().piece_at(from);
        let role = existing.map(|p| p.role).unwrap_or(shakmaty::Role::Queen);

        // Optional promotion suffix (e.g. e7e8q).
        let promotion = if chars.len() > 4 {
            match chars[4] {
                'q' => Some(shakmaty::Role::Queen),
                'r' => Some(shakmaty::Role::Rook),
                'b' => Some(shakmaty::Role::Bishop),
                'n' => Some(shakmaty::Role::Knight),
                _ => None,
            }
        } else {
            None
        };

        // Apply the move. In Free mode there is no legality check: if a piece
        // exists at the from-square its role is used, otherwise a new Queen is
        // spawned. play_unchecked applies the move directly; discarding the
        // (possibly empty) from-square is harmless, and set_piece_at replaces
        // whatever sits at the destination (capture).
        let mv = Move::Normal {
            role,
            from,
            to,
            capture: None,
            promotion,
        };
        self.apply_free_move(mv)
    }

    /// Apply a move without any legality checking (Free mode).
    fn apply_free_move(&mut self, mv: Move) -> Result<(), RulesError> {
        // Use play_unchecked — shakmaty applies the move to the board directly
        // without verifying that it follows chess rules.
        self.position.play_unchecked(mv);
        self.record_free_move(mv)
    }

    /// Shared bookkeeping after a Free-mode move (spawn or normal).
    fn record_free_move(&mut self, mv: Move) -> Result<(), RulesError> {
        // Update en-passant square tracking from the FEN.
        let new_ep = Fen::from_position(&self.position, EnPassantMode::Legal);
        let ep_square = new_ep
            .to_string()
            .split_whitespace()
            .nth(3)
            .and_then(|s| s.parse::<u64>().ok());

        // Fifty-move counter.
        if mv.is_capture() || mv.is_promotion() {
            self.fifty_move_counter = 0;
        } else {
            self.fifty_move_counter = self.fifty_move_counter.saturating_add(1);
        }

        let hash = self
            .position
            .zobrist_hash::<Zobrist64>(EnPassantMode::Legal);
        self.repetition_hashes.push(hash);

        let fen = Fen::from_position(&self.position, EnPassantMode::Legal);
        self.ply_fens.push(fen.to_string());
        self.move_history.push(mv);
        self.last_en_passant = ep_square;

        Ok(())
    }

    /// Apply a `shakmaty::Move` (already validated).
    pub fn apply_move(&mut self, mv: Move) -> Result<(), RulesError> {
        if self.rules_mode == RulesMode::Free {
            // In Free mode, skip legality validation entirely.
            self.position.play_unchecked(mv);
        } else {
            let mut pos = self.position.clone();
            pos = pos
                .play(mv)
                .map_err(|e: PlayError<Chess>| RulesError::PlayError(format!("{e}")))?;
            self.position = pos;
        }

        // Update en-passant square tracking from the FEN.
        let new_ep = Fen::from_position(&self.position, EnPassantMode::Legal);
        let ep_square = new_ep
            .to_string()
            .split_whitespace()
            .nth(3)
            .and_then(|s| s.parse::<u64>().ok());

        // Fifty-move counter.
        if mv.is_capture() || mv.is_promotion() {
            self.fifty_move_counter = 0;
        } else {
            self.fifty_move_counter = self.fifty_move_counter.saturating_add(1);
        }

        let hash = self
            .position
            .zobrist_hash::<Zobrist64>(EnPassantMode::Legal);
        self.repetition_hashes.push(hash);

        let fen = Fen::from_position(&self.position, EnPassantMode::Legal);
        self.ply_fens.push(fen.to_string());
        self.move_history.push(mv);
        self.last_en_passant = ep_square;

        Ok(())
    }

    /// Full move history as UCI strings.
    pub fn move_history_uci(&self) -> Vec<String> {
        self.move_history
            .iter()
            .map(|m| UciMove::from_move(*m, CastlingMode::Chess960).to_string())
            .collect()
    }

    /// PGN move history (SAN format).
    pub fn move_history_san(&self) -> Vec<String> {
        // We need to replay from the start to get SAN with correct numbering.
        let mut moves = Vec::new();
        let mut temp = Game::new();
        for mv in &self.move_history {
            let san = San::from_move(&temp.position, *mv);
            moves.push(san.to_string());
            temp.position = temp.position.play(*mv).expect("move was already validated");
        }
        moves
    }

    /// Whether the side to move still has a king on the board.
    ///
    /// In Free mode a king may have been captured (king captures are
    /// allowed), so this can be false. shakmaty's standard-rule methods
    /// assume a king exists and panic otherwise — every caller must guard
    /// on this before delegating.
    fn has_king_to_move(&self) -> bool {
        self.position
            .board()
            .king_of(self.position.turn())
            .is_some()
    }

    /// Check if the game is over (checkmate, stalemate, etc.).
    /// In Free mode the game never ends by standard chess rules (king
    /// captures are allowed), so this always returns false. In Standard
    /// mode, a side with no king (captured during a mixed Free/Standard
    /// game) is treated as game over.
    pub fn is_game_over(&self) -> bool {
        if self.rules_mode == RulesMode::Free {
            return false;
        }
        if !self.has_king_to_move() {
            return true;
        }
        self.position.is_game_over()
    }

    /// Check if the side to move is in check.
    /// In Free mode there are no movement rules, so this is always false.
    pub fn is_check(&self) -> bool {
        if self.rules_mode == RulesMode::Free || !self.has_king_to_move() {
            return false;
        }
        self.position.is_check()
    }

    /// Check if the side to move is in checkmate.
    /// In Free mode this is always false (no legal-move list, kings may be
    /// captured, so shakmaty's checkmate detection would panic without a king).
    /// A Standard-mode side with no king is treated as checkmated (captured).
    pub fn is_checkmate(&self) -> bool {
        if self.rules_mode == RulesMode::Free {
            return false;
        }
        if !self.has_king_to_move() {
            return true;
        }
        self.position.is_checkmate()
    }

    /// Check if the side to move is in stalemate.
    /// In Free mode this is always false (would panic without a king).
    pub fn is_stalemate(&self) -> bool {
        if self.rules_mode == RulesMode::Free || !self.has_king_to_move() {
            return false;
        }
        self.position.is_stalemate()
    }

    /// Check for threefold repetition.
    pub fn is_threefold_repetition(&self) -> bool {
        let mut seen: std::collections::HashSet<Zobrist64> = std::collections::HashSet::new();
        self.repetition_hashes.iter().any(|&h| {
            if seen.contains(&h) {
                let count = self.repetition_hashes.iter().filter(|&&x| x == h).count();
                count >= 3
            } else {
                seen.insert(h);
                false
            }
        })
    }

    /// Check the fifty-move rule.
    pub fn is_fifty_move_rule(&self) -> bool {
        self.fifty_move_counter >= 100
    }

    /// Check for any draw condition.
    /// In Free mode only the king-independent conditions (threefold
    /// repetition, fifty-move rule) apply — stalemate needs a legal-move
    /// list and would panic without a king.
    pub fn is_draw(&self) -> bool {
        if self.rules_mode == RulesMode::Free {
            return self.is_threefold_repetition() || self.is_fifty_move_rule();
        }
        self.is_threefold_repetition() || self.is_fifty_move_rule() || self.is_stalemate()
    }

    /// Current game state.
    pub fn state(&self) -> GameState {
        if self.rules_mode == RulesMode::Free {
            // Free mode never ends by standard chess rules — only the safe
            // (king-independent) draw conditions can end the game.
            if self.is_threefold_repetition() || self.is_fifty_move_rule() {
                GameState::Draw
            } else {
                GameState::Playing
            }
        } else if self.is_checkmate() {
            GameState::Finished {
                winner: self.turn().other(),
            }
        } else if self.is_draw() {
            GameState::Draw
        } else if self.is_game_over() {
            // Insufficient material or other — treat as draw.
            GameState::Draw
        } else {
            GameState::Playing
        }
    }

    /// The winner if the game is over, None for draws or in-progress.
    pub fn winner(&self) -> Option<PlayerColor> {
        match self.state() {
            GameState::Finished { winner } => Some(winner),
            _ => None,
        }
    }

    /// Export the game as PGN.
    pub fn to_pgn(&self) -> String {
        let san_moves = self.move_history_san();
        let mut pgn = String::new();
        pgn.push_str("[Event \"Chesser-AI Game\"]\n");
        pgn.push_str("[Site \"?\"]\n");
        pgn.push_str("[Date \"???.???.???\"]\n");
        pgn.push_str("[Round \"1\"]\n");
        pgn.push_str("[White \"\"]\n");
        pgn.push_str("[Black \"\"]\n");
        pgn.push_str("[Result \"*\"]\n\n");
        for (i, san) in san_moves.iter().enumerate() {
            if i % 2 == 0 {
                pgn.push_str(&format!("{}. ", i / 2 + 1));
            }
            pgn.push_str(san);
            pgn.push(' ');
        }
        match self.state() {
            GameState::Finished { winner } => {
                let result = if winner == PlayerColor::White {
                    "1-0"
                } else {
                    "0-1"
                };
                pgn.push_str(result);
            }
            GameState::Draw => pgn.push_str("1/2-1/2"),
            GameState::Playing => pgn.push('*'),
        }
        pgn
    }

    /// Generate a compact move list for LLM context: FEN + legal moves.
    pub fn llm_context(&self) -> LlmContext {
        LlmContext {
            fen: self.fen(),
            move_history: self.move_history_uci(),
            legal_moves: self.legal_moves(),
        }
    }

    /// Number of plies played.
    pub fn ply_count(&self) -> usize {
        self.move_history.len()
    }

    /// Toggle the rules mode between Standard and Free.
    pub fn toggle_rules(&mut self) {
        self.rules_mode = match self.rules_mode {
            RulesMode::Standard => RulesMode::Free,
            RulesMode::Free => RulesMode::Standard,
        };
    }

    /// Set the rules mode explicitly.
    pub fn set_rules_mode(&mut self, mode: RulesMode) {
        self.rules_mode = mode;
    }

    /// Get the current rules mode.
    pub fn rules_mode(&self) -> RulesMode {
        self.rules_mode
    }
}

/// Compact context for LLM move requests — no sensitive data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmContext {
    pub fen: String,
    pub move_history: Vec<String>,
    pub legal_moves: Vec<String>,
}

/// Errors from the rules engine.
#[derive(Debug, thiserror::Error)]
pub enum RulesError {
    #[error("invalid FEN: {0}")]
    InvalidFen(String),
    #[error("invalid move: {0}")]
    InvalidMove(String),
    #[error("play error: {0}")]
    PlayError(String),
}

// Re-export for convenience.
pub use shakmaty::fen::Fen as ChessFen;
pub use shakmaty::{CastlingMode as ChessCastlingMode, Move as ChessMove};

#[cfg(test)]
mod tests {
    use super::*;

    // --- RulesMode ---

    #[test]
    fn test_rules_mode_default_is_standard() {
        assert_eq!(RulesMode::default(), RulesMode::Standard);
    }

    #[test]
    fn test_rules_mode_toggle() {
        let mut game = Game::new();
        assert_eq!(game.rules_mode(), RulesMode::Standard);
        game.toggle_rules();
        assert_eq!(game.rules_mode(), RulesMode::Free);
        game.toggle_rules();
        assert_eq!(game.rules_mode(), RulesMode::Standard);
    }

    #[test]
    fn test_rules_mode_set_explicitly() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        assert_eq!(game.rules_mode(), RulesMode::Free);
        game.set_rules_mode(RulesMode::Standard);
        assert_eq!(game.rules_mode(), RulesMode::Standard);
    }

    // --- Standard mode ---

    #[test]
    fn test_standard_mode_accepts_legal_move() {
        let mut game = Game::new();
        assert_eq!(game.rules_mode(), RulesMode::Standard);
        assert!(game.make_move("e2e4").is_ok());
        assert_eq!(game.ply_count(), 1);
    }

    #[test]
    fn test_standard_mode_rejects_illegal_move() {
        let mut game = Game::new();
        // e2e5 is illegal in standard chess (pawn can only move 1-2 squares forward)
        assert!(game.make_move("e2e5").is_err());
        assert_eq!(game.ply_count(), 0);
    }

    #[test]
    fn test_standard_mode_rejects_nonexistent_piece() {
        let mut game = Game::new();
        // a3a4 — no piece on a3
        assert!(game.make_move("a3a4").is_err());
    }

    #[test]
    fn test_standard_mode_rejects_bad_uci() {
        let mut game = Game::new();
        assert!(game.make_move("xyz").is_err());
    }

    #[test]
    fn test_legal_moves_standard_count() {
        let game = Game::new();
        let moves = game.legal_moves();
        // Standard starting position: 20 legal moves
        assert_eq!(moves.len(), 20);
        assert!(moves.contains(&"e2e4".to_string()));
        assert!(moves.contains(&"d2d4".to_string()));
    }

    #[test]
    fn test_turn_switches_after_move() {
        let mut game = Game::new();
        assert_eq!(game.turn(), PlayerColor::White);
        game.make_move("e2e4").unwrap();
        assert_eq!(game.turn(), PlayerColor::Black);
    }

    // --- Free mode ---

    #[test]
    fn test_free_mode_accepts_illegal_move() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        // e2e5 is illegal in standard chess but allowed in free mode
        assert!(game.make_move("e2e5").is_ok());
        assert_eq!(game.ply_count(), 1);
    }

    #[test]
    fn test_free_mode_accepts_any_piece_any_square() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        // Move a pawn far: a2a7
        assert!(game.make_move("a2a7").is_ok());
        assert_eq!(game.ply_count(), 1);
    }

    #[test]
    fn test_free_mode_spawns_from_empty_square() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        // a3a4 — no piece at a3, but Free mode spawns a Queen and moves it.
        assert!(game.make_move("a3a4").is_ok());
        assert_eq!(game.ply_count(), 1);
    }

    #[test]
    fn test_free_mode_legal_moves_is_empty() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        // Free mode has no legal-move list.
        assert!(game.legal_moves().is_empty());
    }

    #[test]
    fn test_free_moves_is_empty() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        // free_moves() returns empty — no move list in Free mode.
        assert!(game.free_moves().is_empty());
    }

    #[test]
    fn test_free_mode_rejects_bad_uci() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        assert!(game.make_move("xyz").is_err());
    }

    #[test]
    fn test_free_mode_rejects_short_uci() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        assert!(game.make_move("e2e").is_err());
    }

    #[test]
    fn test_free_mode_has_no_move_list() {
        let game = Game::new();
        let standard = game.legal_moves().len();
        assert_eq!(standard, 20);

        let mut free_game = Game::new();
        free_game.set_rules_mode(RulesMode::Free);
        // Free mode has no legal-move list at all.
        assert_eq!(free_game.legal_moves().len(), 0);
        assert_eq!(free_game.free_moves().len(), 0);
    }

    #[test]
    fn test_free_mode_move_affects_board() {
        let mut game = Game::new();
        game.set_rules_mode(RulesMode::Free);
        let fen_before = game.fen();
        game.make_move("e2e5").unwrap();
        let fen_after = game.fen();
        assert_ne!(fen_before, fen_after);
    }

    // --- FEN ---

    #[test]
    fn test_from_fen_standard_start() {
        let game =
            Game::from_fen("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1").unwrap();
        assert_eq!(game.turn(), PlayerColor::White);
        assert_eq!(game.legal_moves().len(), 20);
    }

    #[test]
    fn test_from_fen_invalid() {
        assert!(Game::from_fen("not a fen").is_err());
    }

    #[test]
    fn test_fen_roundtrip() {
        let mut game = Game::new();
        let original_fen = game.fen();
        game.make_move("e2e4").unwrap();
        let new_fen = game.fen();
        assert_ne!(original_fen, new_fen);
        // Can reconstruct from the new FEN
        let reconstructed = Game::from_fen(&new_fen).unwrap();
        assert_eq!(reconstructed.fen(), new_fen);
    }

    // --- Game state ---

    #[test]
    fn test_initial_state_is_playing() {
        let game = Game::new();
        assert_eq!(game.state(), GameState::Playing);
    }

    #[test]
    fn test_not_check_at_start() {
        let game = Game::new();
        assert!(!game.is_check());
        assert!(!game.is_checkmate());
        assert!(!game.is_stalemate());
    }

    // --- Move history ---

    #[test]
    fn test_move_history_uci() {
        let mut game = Game::new();
        game.make_move("e2e4").unwrap();
        game.make_move("e7e5").unwrap();
        let history = game.move_history_uci();
        assert_eq!(history, vec!["e2e4", "e7e5"]);
    }

    #[test]
    fn test_move_history_san() {
        let mut game = Game::new();
        game.make_move("e2e4").unwrap();
        game.make_move("e7e5").unwrap();
        let san = game.move_history_san();
        assert_eq!(san[0], "e4");
        assert_eq!(san[1], "e5");
    }

    #[test]
    fn test_ply_count() {
        let mut game = Game::new();
        assert_eq!(game.ply_count(), 0);
        game.make_move("e2e4").unwrap();
        assert_eq!(game.ply_count(), 1);
        game.make_move("e7e5").unwrap();
        assert_eq!(game.ply_count(), 2);
    }

    // --- PGN ---

    #[test]
    fn test_pgn_format() {
        let mut game = Game::new();
        game.make_move("e2e4").unwrap();
        game.make_move("e7e5").unwrap();
        let pgn = game.to_pgn();
        assert!(pgn.contains("[Event"));
        assert!(pgn.contains("[Result"));
        assert!(pgn.contains("e4"));
        assert!(pgn.contains("e5"));
    }

    // --- Checkmate detection ---

    #[test]
    fn test_checkmate_detection() {
        // Scholar's mate: 1.e4 e5 2.Bc4 Nf6 3.Qh5 Nc6 4.Qxf7#
        let mut game = Game::new();
        game.make_move("e2e4").unwrap(); // 1. e4
        game.make_move("e7e5").unwrap(); // e5
        game.make_move("f1c4").unwrap(); // 2. Bc4
        game.make_move("g8f6").unwrap(); // Nf6
        game.make_move("d1h5").unwrap(); // 3. Qh5
        game.make_move("b8c6").unwrap(); // Nc6
        game.make_move("h5f7").unwrap(); // 4. Qxf7#
        assert!(game.is_checkmate());
        assert!(game.is_game_over());
        assert_eq!(
            game.state(),
            GameState::Finished {
                winner: PlayerColor::White
            }
        );
    }

    // --- LLM context ---

    #[test]
    fn test_llm_context() {
        let mut game = Game::new();
        game.make_move("e2e4").unwrap();
        let ctx = game.llm_context();
        assert!(!ctx.fen.is_empty());
        assert_eq!(ctx.move_history, vec!["e2e4"]);
        assert!(!ctx.legal_moves.is_empty());
    }

    // --- Error variants ---

    #[test]
    fn test_rules_error_display() {
        let e = RulesError::InvalidFen("bad".into());
        assert!(e.to_string().contains("invalid FEN"));
        let e = RulesError::InvalidMove("bad".into());
        assert!(e.to_string().contains("invalid move"));
    }
}
