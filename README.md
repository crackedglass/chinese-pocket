# Chinese Pocket

- `backend/` is the Rust package. Its binary runs the Axum API and static server in `web` mode and the Telegram polling bot in `bot` mode. Both processes share a SQLite database.
- `frontend/` is the Svelte and TypeScript package for the Telegram Mini App.

## Run locally

Build the frontend and start the web server from the repository root.

```sh
npm --prefix frontend ci
npm --prefix frontend run build
TELEGRAM_BOT_TOKEN=... APP_SECRET=... cargo run --locked --manifest-path backend/Cargo.toml -- web
```

The server uses port 8000, serves the build from `frontend/dist`, and stores vocabulary in `data/vocabulary.sqlite3`. Override those paths with `PORT`, `FRONTEND_DIST`, or `BOT_DB_PATH`. The Mini App uses Telegram authentication and secure cookies. Use an HTTPS origin for testing inside Telegram. For frontend development, `npm --prefix frontend run dev` proxies API calls to port 8000.

Run the bot in a separate process with the same `BOT_DB_PATH` and `TELEGRAM_BOT_TOKEN`.

```sh
cargo run --locked --manifest-path backend/Cargo.toml -- bot
```

Photo imports use Tesseract with the Chinese Simplified, English, and Russian language packs. Override the executable and languages with `BOT_OCR_BIN` and `BOT_OCR_LANG`. Voice transcription uses FFmpeg for Telegram’s Opus audio and the whisper.cpp CLI. Set `BOT_STT_MODEL` to a multilingual Whisper GGML model file, `BOT_STT_BIN` if `whisper-cli` is outside your PATH, and optionally `BOT_STT_VAD_MODEL` to a voice activity detection model file. `BOT_STT_LANGUAGE` accepts `ru`, `en`, or an empty value for auto-detection. Select model quantization via the model file. The container includes the CPU build of Whisper. Docker Compose looks for the model at `/data/ggml-large-v3.bin` by default. [whisper.cpp documentation](https://github.com/ggml-org/whisper.cpp/tree/v1.8.2)

Docker Compose uses the existing `chinese_data` volume. Existing databases are opened in place, with a pre-migration SQLite backup created when legacy cleanup is required.

To load the bundled HSK vocabulary into a user's personal dictionary, pass that user's Telegram ID and the JSON file to the backend.

```sh
cargo run --locked --manifest-path backend/Cargo.toml -- import-words TELEGRAM_USER_ID backend/hsk1.json
```

## Checks

```sh
cargo test --locked --manifest-path backend/Cargo.toml
npm --prefix frontend run check
npm --prefix frontend run build
```
