# thermocap (`thcap`)

Single-binary Rust thermal cap CLI for Apple Silicon macOS — direct `IOKit` / `CoreFoundation` AppleSMC FFI, smooth fan curves, atomic multi-session lease arbitration, and zero Swift/Xcode CLT runtime dependency.

## Features

- **Direct AppleSMC FFI**: 80-byte `SMCParamStruct` layout calling `IOKit` + `CoreFoundation` directly from Rust (no Swift compiler or Xcode CLT required).
- **Apple Silicon M1–M6 Sensors**: Generational CPU/GPU sensor tables plus SoC, SSD, and battery readings, with `Ftst` unlock handling for M3/M4 Pro/Max.
- **Smooth Quiet Thermal Curves**: Stays silent (OS `auto`) until `T - 6°C`, smoothly glides `15% -> 45% -> 100%` in 5% increments with EMA smoothing, 3s start debounce, 1°C downward deadband, OS `auto` floor guard, and 15s release hold.
- **Layered Hardware Safety**: Unconditional hardware floor (`>= 80°C` -> min `70%`, `>= 90°C` avg / `>= 98°C` peak -> `100%`) enforced both in SMC writes and the detached watchdog.
- **Atomic Lease Arbitration**: Safe concurrent sessions via `~/Library/Caches/thermocap/state.json` and `mkdir` lockfiles, compatible with `pi-thermocap`.
- **Single-Binary Privilege Separation**: `sudo thcap setup` installs a root-owned copy at `/Library/PrivilegedHelperTools/thermocap-smc` that kernel-locks itself into strict SMC-only mode.

## Installation

### npm (Prebuilt Apple Silicon Binary)

```bash
npm install -g thermocap
sudo thcap setup
thcap doctor
```

Or run directly with `npx thermocap`.

### Cargo

```bash
cargo install thermocap
sudo thcap setup
thcap doctor
```

### Homebrew (Tap)

```bash
brew install narm-dev/tap/thermocap
sudo thcap setup
thcap doctor
```

## Usage

```bash
# Show current thermal & fan status
thcap
thcap status --json

# Hold CPU/GPU below 80°C for 10 minutes
thcap 80 --ttl 600 --reason "ollama qwen"

# Wrap a command with automatic cooldown release on exit
thcap run 80 --cooldown 45 -- ollama run qwen2.5:32b
thcap run -- cargo build --release

# Clear all active caps and return to macOS automatic control
thcap off

# Inspect sensors & verify setup
thcap sensors
thcap scan
thcap doctor

# Remove privileged helper & sudoers entry
sudo thcap uninstall
```

## Building from Source

```bash
cargo build --release
```

Release artifacts are built on stable Rust (`opt-level = "z"`, LTO, stripped, `panic = "abort"`, `-C force-unwind-tables=no`) — see [.github/workflows/release.yml](.github/workflows/release.yml).

## License

MIT — Copyright (c) 2026 [narm-dev](https://narm.dev)
