<!-- project-index-summary: Rapid development of Tauri apps -->

# Tauron ⚡

**Ship desktop apps without touching Rust.**

Tauron wraps Tauri into a zero-config CLI. Write TypeScript, run one command, get a native binary. That's it.

## Why?

Tauri is great, but the toolchain is heavy. Rust compilation takes forever. Cargo downloads half the internet. You just want to build a simple app.

Tauron skips all of that. It ships with prebuilt Tauri shells for each platform. Your TypeScript gets compiled and injected into the shell. Build times drop from minutes to seconds.

## Install

```bash
curl -fsSL https://tauron.dev/install.sh | sh
```

## Commands

### `tauron create <name>`

Scaffolds a minimal hello-world project. One config file, one source file, nothing else.

```bash
tauron create my-app
cd my-app
```

### `tauron dev`

Starts the app in development mode. Hot reload included—edit your code, see changes instantly. No manual restarts.

```bash
tauron dev
```

### `tauron build`

Produces a release binary for your current platform.

```bash
tauron build              # full binary
tauron build --no-bin     # compile TS only (for CI/testing)
```

## Project layout

```
my-app/
├── tauron.json      # window size, title, permissions
└── src/
    └── main.ts      # your app entry point
```

## Philosophy

- **TypeScript-first** — Rust stays hidden inside the prebuilt shell
- **Fast feedback** — dev mode boots in under a second
- **Minimal config** — sensible defaults, override when needed
- **Single binary output** — no installers, no dependencies

## Status

Early development. Expect breaking changes.

## License

MIT
