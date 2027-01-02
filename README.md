# Chesser-AI

Ein vollständiges Schach-KI-Projekt in Rust, mit Regel-Toggle, KI-vs-KI-Arena und LLM-Integration.

## Features

- **Schachengine** — vollwertige Regel-Engine basierend auf [shakmaty 0.30](https://crates.io/crates/shakmaty)
- **Regel-Toggle** — Knopf/Befehl, um die Schach-Bewegungsregeln an/aus zu schalten
  - `Standard`-Modus: nur legale Züge erlaubt
  - `Free`-Modus: alle Figuren können auf jedes Feld gezogen werden (Spieler, KI und Bots)
- **Spielmodi**:
  - `play` — Spiel gegen Bot oder LLM-KI (interaktiv)
  - `arena` — KI-vs-KI-Turnier mit Telemetrie und PGN-Export
- **Bot-Spieler**: Random, Material-Evaluator, UCI-Engine (z. B. Stockfish)
- **LLM-Spieler**: Kilo-Gateway oder lokaler Ollama-Server
- **Resilience** — Backoff-Wiederholung bei Rate-Limiting
- **Telemetrie** — JSONL-Ausgabe mit Zug-Latenz, Fehlern und Spielstatistiken

## Build

```bash
cargo build --release
```

Binary: `target/release/chesser`

## Nutzung

### Interaktives Spiel

```bash
# Standard-Schach gegen Random-Bot
chesser play --opponent random

# Freies Schach (keine Bewegungsregeln)
chesser play --opponent random --rules free

# Während des Spiels per "toggle" umschalten
chesser play --opponent random
# → Your move: toggle
```

### Arena (KI vs KI)

```bash
# Zwei LLMs mit unabhängigen Regel-Modi
chesser arena --white llm --black random \
    --white-rules standard --black-rules free

# Bots mit Telemetrie- und PGN-Ausgabe
chesser arena --white random --black material \
    --telemetry games.jsonl --pgn-dir ./pgn
```

### Optionen

| Befehl | Option | Beschreibung |
|--------|--------|--------------|
| `play` | `--rules` | Initialer Regel-Modus: `standard` oder `free` |
| `play` | `--opponent` | `random`, `material`, `uci`, `llm` |
| `arena` | `--white-rules` | Regel-Modus für Weiß |
| `arena` | `--black-rules` | Regel-Modus für Schwarz |
| `arena` | `--games` | Anzahl Partien |
| `arena` | `--max-plies` | Max. Zuglimit pro Partie |
| `arena` | `--telemetry` | JSONL-Telemetrie-Datei |
| `arena` | `--pgn-dir` | PGN-Ausgabe-Verzeichnis |

## Architektur

```
crates/chesser-core/
├── rules.rs       — Spielregeln, FEN/PGN, Zugvalidierung, RulesMode
├── bot.rs         — Bots (Random, Material, UCI-Engine)
├── llm.rs         — LLM-Provider (Kilo, Ollama)
├── resilience.rs  — Backoff & Rate-Limit-Resilienz
├── arena.rs       — Turnier-Engine mit Telemetrie
└── lib.rs         — Public API

crates/chesser-cli/
└── main.rs        — CLI-Einstiegspunkt (clap)
```

## Regel-Toggle

Der Regel-Toggle funktioniert auf drei Ebenen:

1. **Spieler** — Im `play`-Modus tippe `toggle` (oder `rules`), um zwischen Standard- und Frei-Modus zu wechseln.
2. **KI vs KI (Arena)** — Jede Seite hat einen eigenen Regel-Modus via `--white-rules` / `--black-rules`. Während einer Partie wird vor jedem Zug der entsprechende Modus aktiviert.
3. **Bots** — Alle Bots nutzen `game.legal_moves()`, das den aktuellen `RulesMode` respektiert. Im Frei-Modus gibt es alle möglichen From→To-Züge zurück.

## CI & Release

GitHub Actions build automatisch alle Platformen und Package-Formate:

### CI (jeder Push / PR)

| Job | Plattform | gemacht |
|-----|-----------|---------|
| `build-linux` | Ubuntu | check, test, release build |
| `build-macos` | macOS 14 | check, test |
| `build-windows` | Windows | check, test, release build |
| `clippy` | Ubuntu | clippy + fmt check |

### Release (Tag `v*`)

Beim Push eines Tags `v*` (z.B. `v0.1.0`) werden 5 parallele Jobs ausgeführt:

| Job | Output |
|-----|--------|
| `.deb` | Debian-Package (`cargo-deb`) |
| `.flatpak` | Flatpak-Bundle |
| `.dmg` | macOS Disk-Image |
| `.exe` | Windows-Binary |
| `.msi` | Windows Installer (WiX) |

Alle Package-Formate werden automatisch an das GitHub Release angehängt.

**Release auslösen:**

```bash
git tag v0.1.0
git push origin v0.1.0
```

## Lizenz

GPL-3.0
