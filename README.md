# MediPOS (desktop)

Offline-first pharmacy point of sale. Tauri v2 + Rust + encrypted SQLite (SQLCipher); Next.js UI served locally.
No server, no internet needed. Each install keeps its own data.

- **Data:** `medipos.db` in the OS app-data folder (`~/Library/Application Support/com.medishelf.pos`, `%APPDATA%\com.medishelf.pos`). AES-256 encrypted; the key lives in the macOS Keychain / Windows Credential Manager (Linux: `db.key` file, 0600).
- **Backups:** automatic daily + before every upgrade (`backups/`), plus passphrase-protected backup/restore and JSON export under *Account > Backup*. Keep the passphrase: it is the only way to restore on a new computer.
- **Owner password reset:** use the recovery key shown at first-run setup.

## Develop
```
npm install
npm run desktop:dev      # tauri dev
cd src-tauri && cargo test
```
On macOS 27 with older Command Line Tools, build with `SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk`.

## Installers
`npm run desktop:build` builds for the current OS. GitHub Actions (`Desktop installers`) builds Windows `.exe`/`.msi`, macOS `.dmg` (Apple Silicon + Intel) and Linux packages: run it manually or push a `v*` tag. Installers are unsigned, so Windows SmartScreen / macOS Gatekeeper will warn on first launch (macOS: right-click > Open).
