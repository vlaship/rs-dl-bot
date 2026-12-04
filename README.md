# rs-dl-bot

Family Telegram bot that quietly downloads media from shared links (YouTube, TikTok, Instagram, X, VK, RuTube, Threads, Reddit, LinkedIn, Pinterest, Dzen, OK, Twitch) at **720p by default**, with a one-tap **HD** upgrade that edits the same message in place.

## Features

- Multi-link extraction from messages (plain text, captions, and `TextLink` entities) into a concurrent FIFO download queue (`CONCURRENCY`)
- Silent URL interception + `⏳` / `😢` reactions (no chat spam)
- Clean `post` link + post text caption on videos, photos, and albums (`<a href="...">post</a>\n<text>`)
- Inline `🎬 1080p+` button → `editMessageMedia` HD swap, and `⬇️ Всё равно скачать` override for videos exceeding `MAX_DURATION_SECS`
- Native extractors for X/Twitter (`fxtwitter`) and Threads (including `/share/` and `/t/`), plus `yt-dlp` (with Reddit `curl_cffi` Chrome impersonation) and `gallery-dl`
- Automatic mirror normalization (`fixupx.com`, `fixvx.com`, `vxtwitter.com`, `fxtwitter.com` → `x.com`; `kkinstagram.com` → `instagram.com`) and tracking query parameter removal
- SQLite `file_id` + caption cache in `data/bot.db` for instant re-sends
- Domain proxies (`RU_PROXY_URL`, `DEFAULT_PROXY_URL`) and `cookies/*.txt`

## Quick server setup (Docker + GHCR)

```sh
curl -fsSL https://raw.githubusercontent.com/<owner>/rs-dl-bot/main/setup.sh | REPO=<owner>/rs-dl-bot sh
```

Then in `rs-dl-bot/`:

1. Edit `.env` (`BOT_TOKEN`, `ALLOWED_CHATS` / `ALLOWED_USERS`, `TELEGRAM_API_ID`, `TELEGRAM_API_HASH`).
2. Optionally place `cookies/*.txt` (`instagram.txt`, `youtube.txt`, `vk.txt`, `reddit.txt`, `linkedin.txt`) into `./cookies/`.
3. Start with `Makefile` shortcuts:
   - `make u` (`update`): pull image from GHCR, start containers, follow logs
   - `make b` (`build`): build local image, start containers, follow logs
   - `make r` (`restart`): restart `rs-dl-bot` container, follow logs
   - `make l` (`logs`): follow `rs-dl-bot` logs
   - `make t` (`update-tools`): update `yt-dlp`, `gallery-dl`, `bgutil-ytdlp-pot-provider`, and `curl_cffi` inside the container

Data and cookies are mounted from `./data:/data` and `./cookies:/cookies:ro`. Local `telegram-bot-api` raises the upload limit to ~2 GB (needed for long 1080p+).

Optional YouTube PO tokens:

```bash
# Set POT_PROVIDER_URL=http://bgutil-pot-provider:4416 in .env
docker compose --profile pot up -d
```

## Local run (Windows)

1. Install [Rust](https://rustup.rs/) and media tools:
   ```powershell
   winget install yt-dlp.yt-dlp
   winget install Gyan.FFmpeg
   winget install mikf.gallery-dl
   ```
2. Copy `.env.example` → `.env`, set `BOT_TOKEN`, `ALLOWED_CHATS` / `ALLOWED_USERS`, `DB_PATH=data/bot.db`, and `COOKIES_DIR=cookies`.
3. Get chat/user IDs via `/id` in the bot or family group.
4. `cargo run`

Without local tools the bot still starts; downloads fail until tools or Docker are available.
