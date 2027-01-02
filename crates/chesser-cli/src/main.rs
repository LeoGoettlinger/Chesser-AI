//! Chesser-AI CLI — play against bots/LLMs and run KI-vs-KI arenas.
//!
//! Subcommands:
//!   `play`   — human vs Bot/AI with a terminal board
//!   `arena`  — batch matches with JSONL telemetry and PGN export

use clap::{Parser, Subcommand, ValueEnum};
use rand::Rng;
use std::path::PathBuf;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Command::Play(args) => {
            if let Err(e) = cmd_play(args).await {
                eprintln!("Error: {e}");
                return ExitCode::FAILURE;
            }
        }
        Command::Arena(args) => {
            if let Err(e) = cmd_arena(args).await {
                eprintln!("Error: {e}");
                return ExitCode::FAILURE;
            }
        }
        Command::Models(args) => {
            if let Err(e) = cmd_models(args).await {
                eprintln!("Error: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    ExitCode::SUCCESS
}

/// Chesser-AI — modular chess with LLM and bot opponents.
#[derive(Debug, Parser)]
#[command(name = "chesser", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Play a game against a bot or LLM AI.
    Play(PlayArgs),
    /// Run batch matches between two players with telemetry.
    Arena(ArenaArgs),
    /// List available LLM models.
    Models(ModelsArgs),
}

#[derive(Debug, Parser)]
struct PlayArgs {
    /// Opponent type.
    #[arg(long, value_enum, default_value_t = Opponent::Random)]
    opponent: Opponent,

    /// LLM provider: kilo (default) or ollama (local).
    #[arg(long, value_enum, default_value_t = LlmKind::Kilo)]
    provider: LlmKind,

    /// Model name to use (Kilo: e.g. kilo-auto/free).
    #[arg(long, default_value = "kilo-auto/free")]
    model: String,

    /// Path to a UCI engine binary (e.g. stockfish).
    #[arg(long)]
    engine: Option<String>,

    /// Skill level for UCI engines (0-20).
    #[arg(long, default_value_t = 0)]
    skill: u8,

    /// Move time in milliseconds for UCI engines.
    #[arg(long, default_value_t = 1000)]
    movetime: u64,

    /// Starting FEN (default: standard start).
    #[arg(long)]
    fen: Option<String>,

    /// Output PGN file after the game.
    #[arg(long)]
    pgn: Option<PathBuf>,

    /// Initial rules mode: standard (default) or free.
    #[arg(long, value_enum, default_value_t = RulesModeArg::Standard)]
    rules: RulesModeArg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RulesModeArg {
    Standard,
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Opponent {
    Random,
    Material,
    Uci,
    Llm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum LlmKind {
    Kilo,
    Ollama,
}

#[derive(Debug, Parser)]
struct ArenaArgs {
    /// White player type.
    #[arg(long, value_enum, default_value_t = PlayerKind::Llm)]
    white: PlayerKind,

    /// Black player type.
    #[arg(long, value_enum, default_value_t = PlayerKind::Llm)]
    black: PlayerKind,

    /// LLM provider for both sides (or each side individually).
    #[arg(long, value_enum, default_value_t = LlmKind::Kilo)]
    provider: LlmKind,

    /// White model name.
    #[arg(long, default_value = "kilo-auto/free")]
    white_model: String,

    /// Black model name (different model = AI vs AI faceoff).
    #[arg(long, default_value = "kilo-auto/free")]
    black_model: String,

    /// Number of games to play.
    #[arg(long, default_value_t = 1)]
    games: usize,

    /// Switch colors between games.
    #[arg(long, default_value_t = true)]
    switch: bool,

    /// Max plies per game.
    #[arg(long, default_value_t = 200)]
    max_plies: usize,

    /// Fallback on invalid move: random or forfeit.
    #[arg(long, default_value = "random")]
    fallback: String,

    /// Path to a UCI engine binary (for bot players).
    #[arg(long)]
    engine: Option<String>,

    /// White player rules mode: standard (default) or free.
    #[arg(long, value_enum, default_value_t = RulesModeArg::Standard)]
    white_rules: RulesModeArg,

    /// Black player rules mode: standard (default) or free.
    #[arg(long, value_enum, default_value_t = RulesModeArg::Standard)]
    black_rules: RulesModeArg,

    /// Output JSONL telemetry file.
    #[arg(long)]
    telemetry: Option<PathBuf>,

    /// Output PGN directory.
    #[arg(long)]
    pgn_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PlayerKind {
    Random,
    Material,
    Uci,
    Llm,
}

#[derive(Debug, Parser)]
struct ModelsArgs {
    /// LLM provider.
    #[arg(long, value_enum, default_value_t = LlmKind::Kilo)]
    provider: LlmKind,
}

// ---------------------------------------------------------------------------
// play
// ---------------------------------------------------------------------------

async fn cmd_play(args: PlayArgs) -> anyhow::Result<()> {
    use chesser_core::rules::{Game, PlayerColor};
    use chesser_core::bot::{ChessPlayer, MaterialBot, RandomBot, UciEngine, UciConfig};
    use chesser_core::llm::{KiloProvider, KiloConfig, OllamaProvider, OllamaConfig, LlmProvider, LlmRequest};
    use chesser_core::resilience::{ResilientClient, ResilienceConfig};

    let mut game = match &args.fen {
        Some(fen) => Game::from_fen(fen)?,
        None => Game::new(),
    };

    // Set initial rules mode.
    if args.rules == RulesModeArg::Free {
        game.set_rules_mode(chesser_core::rules::RulesMode::Free);
    }

    // Build the opponent.
    let opponent: Box<dyn ChessPlayer> = match args.opponent {
        Opponent::Random => Box::new(RandomBot::new()),
        Opponent::Material => Box::new(MaterialBot::new()),
        Opponent::Uci => {
            let path = args.engine.clone().unwrap_or_else(|| "stockfish".to_string());
            let cfg = UciConfig {
                path,
                skill_level: args.skill,
                move_time_ms: args.movetime,
                ..Default::default()
            };
            Box::new(UciEngine::new(cfg))
        }
        Opponent::Llm => {
            let provider = make_llm_provider(args.provider, &args.model);
            let resilience = ResilienceConfig::default();
            let client = ResilientClient::new(provider, resilience);
            Box::new(LlmPlayPlayer::new(client, args.model.clone()))
        }
    };

    draw_board(&game);
    println!();
    println!("You play White. Opponent: {}", opponent.name());
    println!("Enter moves in UCI (e.g. e2e4). Type 'toggle' to switch rules on/off. 'quit' to exit.\n");

    let mut game = game;
    let mut opponent = opponent;

    while !game.is_game_over() {
        // Human (White) moves first.
        if game.turn() == PlayerColor::White {
            let uci = read_line("Your move: ").await?;
            if uci.trim().eq_ignore_ascii_case("quit") {
                println!("Game aborted.");
                break;
            }
            if uci.trim().eq_ignore_ascii_case("toggle") || uci.trim().eq_ignore_ascii_case("rules") {
                game.toggle_rules();
                println!("Rules mode: {}", match game.rules_mode() {
                    chesser_core::rules::RulesMode::Standard => "Standard",
                    chesser_core::rules::RulesMode::Free => "Free (no movement rules)",
                });
                continue;
            }
            match game.make_move(&uci.trim()) {
                Ok(()) => {
                    draw_board(&game);
                }
                Err(e) => {
                    eprintln!("Invalid move: {e}");
                    continue;
                }
            }
        }

        // Opponent moves.
        if game.is_game_over() {
            break;
        }

        let mv = opponent.choose_move(&game).await.map_err(|e| anyhow::anyhow!(e))?;
        let is_legal = if game.rules_mode() == chesser_core::rules::RulesMode::Free {
            mv.len() >= 4
        } else {
            game.legal_moves().contains(&mv)
        };
        if is_legal {
            game.make_move(&mv)?;
            draw_board(&game);
            println!("Opponent ({}): {}", opponent.name(), mv);
            println!();
        } else {
            // Fallback to random.
            let moves = game.legal_moves();
            if let Some(m) = moves.first() {
                game.make_move(m)?;
                draw_board(&game);
                println!("Opponent ({}): {} (fallback)", opponent.name(), m);
            }
            println!();
        }
    }

    // Game over.
    println!();
    match game.state() {
        chesser_core::rules::GameState::Finished { winner } => {
            if winner == PlayerColor::White {
                println!("✓ You win!");
            } else {
                println!("✗ You lose.");
            }
        }
        chesser_core::rules::GameState::Draw => println!("= Draw."),
        chesser_core::rules::GameState::Playing => println!("Game ended."),
    }

    if let Some(pgn_path) = &args.pgn {
        std::fs::write(pgn_path, game.to_pgn())?;
        println!("PGN saved to {}", pgn_path.display());
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// arena
// ---------------------------------------------------------------------------

async fn cmd_arena(args: ArenaArgs) -> anyhow::Result<()> {
    use chesser_core::arena::{ArenaConfig, ArenaMatch, run_llm_arena};
    use chesser_core::bot::{ChessPlayer, MaterialBot, RandomBot, UciEngine, UciConfig};
    use chesser_core::llm::{KiloProvider, KiloConfig, OllamaProvider, OllamaConfig, LlmProvider};
    use chesser_core::resilience::ResilienceConfig;

    let white_rules_mode = match args.white_rules {
        RulesModeArg::Standard => chesser_core::rules::RulesMode::Standard,
        RulesModeArg::Free => chesser_core::rules::RulesMode::Free,
    };
    let black_rules_mode = match args.black_rules {
        RulesModeArg::Standard => chesser_core::rules::RulesMode::Standard,
        RulesModeArg::Free => chesser_core::rules::RulesMode::Free,
    };

    let config = ArenaConfig {
        num_games: args.games,
        color_switch: args.switch,
        max_plies: args.max_plies,
        invalid_move_fallback: args.fallback.clone(),
        white_rules_mode,
        black_rules_mode,
    };

    // Build white and black players.
    let white_box: Box<dyn ChessPlayer> = build_arena_player(&args, true, &args.white_model)?;
    let black_box: Box<dyn ChessPlayer> = build_arena_player(&args, false, &args.black_model)?;

    println!(
        "Starting arena: {} vs {} — {} games (color switch: {})\n",
        white_box.name(),
        black_box.name(),
        args.games,
        args.switch
    );

    // Run the match.
    let outcome = if args.white == PlayerKind::Llm || args.black == PlayerKind::Llm {
        // If both are LLM, use run_llm_arena for resilience.
        if args.white == PlayerKind::Llm && args.black == PlayerKind::Llm {
            let white_provider = make_llm_provider(args.provider, &args.white_model);
            let black_provider = make_llm_provider(args.provider, &args.black_model);
            run_llm_arena(white_provider, black_provider, config, ResilienceConfig::default())
                .await
                .map_err(|e| anyhow::anyhow!(e))?
        } else {
            // Mixed: build an ArenaMatch directly.
            ArenaMatch::new(white_box, black_box, config)
            .run()
            .await
            .map_err(|e| anyhow::anyhow!(e))?
        }
    } else {
        // Bot vs Bot.
        ArenaMatch::new(white_box, black_box, config)
            .run()
            .await
            .map_err(|e| anyhow::anyhow!(e))?
    };

    // Print summary.
    println!("\n=== Match Summary ===");
    for g in &outcome.games {
        println!(
            "Game {}: {} vs {} — {} ({} plies, {} rate limits, {} invalid moves)",
            g.game_number, g.white_player, g.black_player, g.result, g.ply_count,
            g.rate_limit_count, g.invalid_move_count
        );
    }
    println!(
        "\nTotal: {} plies, {} rate limits, {} invalid moves",
        outcome.total_plies, outcome.total_rate_limits, outcome.total_invalid_moves
    );

    // Export telemetry.
    if let Some(tel_path) = &args.telemetry {
        std::fs::write(tel_path, outcome.to_jsonl())?;
        println!("Telemetry saved to {}", tel_path.display());
    }

    // Export PGN.
    if let Some(pgn_dir) = &args.pgn_dir {
        std::fs::create_dir_all(pgn_dir)?;
        for (i, game) in outcome.games.iter().enumerate() {
            let pgn = format!(
                "[Event \"Chesser-AI Arena\"]\n[Round \"{}\"]\n[White \"{}\"]\n[Black \"{}\"]\n[Result \"{}\"]\n\n*\n",
                i + 1, game.white_player, game.black_player, game.result
            );
            std::fs::write(pgn_dir.join(format!("game_{}.pgn", i + 1)), pgn)?;
        }
        println!("PGN files saved to {}", pgn_dir.display());
    }

    Ok(())
}

fn build_arena_player(
    args: &ArenaArgs,
    is_white: bool,
    model: &str,
) -> anyhow::Result<Box<dyn ChessPlayer>> {
    use chesser_core::bot::{ChessPlayer, MaterialBot, RandomBot, UciEngine, UciConfig};
    use chesser_core::llm::{KiloProvider, KiloConfig, OllamaProvider, OllamaConfig, LlmProvider};
    use chesser_core::resilience::{ResilientClient, ResilienceConfig};

    let kind = if is_white { args.white } else { args.black };

    match kind {
        PlayerKind::Random => Ok(Box::new(RandomBot::with_name("Random"))),
        PlayerKind::Material => Ok(Box::new(MaterialBot::with_name("Material"))),
        PlayerKind::Uci => {
            let path = args.engine.clone().unwrap_or_else(|| "stockfish".to_string());
            let cfg = UciConfig {
                path,
                move_time_ms: 1000,
                ..Default::default()
            };
            Ok(Box::new(UciEngine::new(cfg)))
        }
        PlayerKind::Llm => {
            let provider = make_llm_provider(args.provider, model);
            let resilience = ResilienceConfig::default();
            let client = ResilientClient::new(provider, resilience);
            Ok(Box::new(LlmPlayPlayer::new(client, model.to_string())))
        }
    }
}

// ---------------------------------------------------------------------------
// models
// ---------------------------------------------------------------------------

async fn cmd_models(args: ModelsArgs) -> anyhow::Result<()> {
    use chesser_core::llm::{KiloConfig, KiloProvider, LlmProvider, OllamaConfig, OllamaProvider};

    match args.provider {
        LlmKind::Kilo => {
            let cfg = KiloConfig::from_env();
            let provider = KiloProvider::new(cfg);
            println!("Kilo Gateway models (fallback chain):");
            for m in provider.available_models() {
                println!("  - {}", m);
            }
            println!("\nDefault model: {}", provider.model_name());
        }
        LlmKind::Ollama => {
            let cfg = OllamaConfig::from_env();
            let base_url = cfg.base_url.clone();
            let provider = OllamaProvider::new(cfg);
            println!("Ollama model: {}", provider.model_name());
            println!("Base URL: {}", base_url);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_llm_provider(kind: LlmKind, model: &str) -> Box<dyn chesser_core::llm::LlmProvider> {
    use chesser_core::llm::{KiloConfig, KiloProvider, OllamaConfig, OllamaProvider};
    match kind {
        LlmKind::Kilo => {
            let cfg = KiloConfig::from_env();
            let cfg = if !model.is_empty() && model != "kilo-auto/free" {
                let mut cfg = cfg;
                cfg.model = model.to_string();
                cfg
            } else {
                cfg
            };
            Box::new(KiloProvider::new(cfg))
        }
        LlmKind::Ollama => {
            let mut cfg = OllamaConfig::from_env();
            if !model.is_empty() {
                cfg.model = model.to_string();
            }
            Box::new(OllamaProvider::new(cfg))
        }
    }
}

/// Adapter for LLM play in the `play` command.
struct LlmPlayPlayer {
    client: std::sync::Arc<tokio::sync::Mutex<ResilientClient>>,
    name: String,
}

impl LlmPlayPlayer {
    fn new(client: ResilientClient, name: String) -> Self {
        LlmPlayPlayer {
            client: std::sync::Arc::new(tokio::sync::Mutex::new(client)),
            name,
        }
    }
}

#[async_trait::async_trait]
impl ChessPlayer for LlmPlayPlayer {
    fn name(&self) -> &str {
        &self.name
    }

    async fn choose_move(&self, game: &Game) -> Result<String, chesser_core::bot::BotError> {
        use chesser_core::llm::LlmRequest;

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
                    let is_legal = if game.rules_mode() == chesser_core::rules::RulesMode::Free {
                        mv.uci.len() >= 4
                    } else {
                        game.legal_moves().contains(&mv.uci)
                    };
                    if is_legal {
                        return Ok(mv.uci);
                    }
                    feedback = Some(format!(
                        "The move {} is not in the legal moves list. Choose from: {}",
                        mv.uci,
                        game.legal_moves().join(", ")
                    ));
                }
                Err(e) => {
                    return Err(chesser_core::bot::BotError::Engine(e.to_string()));
                }
            }
        }

        let moves = game.legal_moves();
        if moves.is_empty() {
            return Err(chesser_core::bot::BotError::Engine("no legal moves".to_string()));
        }
        let mut rng = rand::thread_rng();
        Ok(moves[rng.gen_range(0..moves.len())].clone())
    }
}

// Re-import for the impl block.
use chesser_core::bot::ChessPlayer;
use chesser_core::rules::Game;
use chesser_core::resilience::ResilientClient;

// ---------------------------------------------------------------------------
// Terminal board rendering
// ---------------------------------------------------------------------------

fn draw_board(game: &Game) {
    use shakmaty::{Color, File, Position, Rank, Role, Square};
    use chesser_core::rules::PlayerColor;

    println!();
    println!("   a b c d e f g h");
    println!("  +-----------------");

    let board = game.position().board();
    for rank in (0..8).rev() {
        let mut row = String::from(format!("{} |", rank + 1));
        for file in 0..8 {
            let sq = Square::from_coords(File::new(file as u32), Rank::new(rank as u32));
            match board.piece_at(sq) {
                Some(piece) => {
                    let ch = piece_char(piece.role, piece.color);
                    row.push(' ');
                    row.push(ch);
                    row.push(' ');
                }
                None => {
                    row.push_str(" . ");
                }
            }
        }
        println!("{}", row);
    }
    println!("   +-----------------");
    if game.turn() == PlayerColor::White {
        println!("   WHITE to move");
    } else {
        println!("   BLACK to move");
    }

    if game.is_check() {
        println!("   [CHECK!]");
    }
}

fn piece_char(role: shakmaty::Role, color: shakmaty::Color) -> char {
    let (upper, lower) = match role {
        shakmaty::Role::King => ('K', 'k'),
        shakmaty::Role::Queen => ('Q', 'q'),
        shakmaty::Role::Rook => ('R', 'r'),
        shakmaty::Role::Bishop => ('B', 'b'),
        shakmaty::Role::Knight => ('N', 'n'),
        shakmaty::Role::Pawn => ('P', 'p'),
        _ => ('?', '?'),
    };
    match color {
        shakmaty::Color::White => upper,
        shakmaty::Color::Black => lower,
    }
}

async fn read_line(prompt: &str) -> anyhow::Result<String> {
    print!("{prompt}");
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut line = String::new();
    tokio::task::block_in_place(|| {
        std::io::stdin().read_line(&mut line)
    })?;
    Ok(line.trim().to_string())
}
