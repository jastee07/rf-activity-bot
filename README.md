# Rent Free activity bot

Licensed under the [MIT License](LICENSE).

A Discord-first leaderboard in Rust. It reads the existing clan activity export and provides interactive standings, member rank summaries, monthly comparisons, and staff-controlled recaps. The bot runs independently of the historical leaderboard website.

Messages use Discord Components V2: green-accented containers, headings, a separated podium, grouped member statistics, dividers, and controls inside the container. All text remains selectable; no images or HTML/CSS are used. Recaps use a gold accent.

`src/native.rs` builds the documented Components V2 payloads and sends them through Serenity's existing rate-limited HTTP methods. The stable SDK safely ignores unsupported display components on receive; interactions still carry the custom IDs and dropdown values used by the handlers. Existing legacy leaderboard messages are upgraded when their controls are used.

Rust + Serenity provides a single portable process for a NAS or DigitalOcean host. Rankings, presentation, storage, and Discord interaction handling are separate modules. The current activity source is JSON; a future database adapter replaces `ActivityRepository` without changing the commands.

## Local use

Install a stable Rust toolchain (1.88 or newer). Run from this repository directory:

```sh
cargo run --locked -- --source local --data examples/activity.json check
cargo run --locked -- --source local --data examples/activity.json preview --output previews
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The commands above use `examples/activity.json`, a synthetic dataset with fictional names, IDs, and activity. `check` validates it without Discord credentials. `preview` writes the data embeds and controls to `embeds.json`. It defaults to the latest exported message month and that month's leading member. Choose a specific member by internal Discord ID with `--member ID`, or a month with `--month 2026-11`. IDs are lookup keys and do not appear in member summaries.

Command options `--data PATH`, `--state PATH`, and `--watermark PATH` can override paths. Environment variables are shown in `.env.example`. No credentials are required for `check`, `preview`, or `mark-complete`.

## Private deployment data

This repository contains code and synthetic examples only. Keep live exports and their Git history in a separate private repository. Never copy a live export into `examples/`, tests, CI inputs, or public preview artifacts.

For local-file mode, create the ignored `leaderboards/` directory and place the private export at `leaderboards/combined-leaderboard.json`. Alternatively, configure the private GitHub source below. The bot reads that source; it does not push exports or change the upstream sync. Runtime state, previews, and `.env` files are ignored. CI explicitly uses synthetic data and requires no deployment credentials.

## Discord connection, when ready

1. Create a dedicated application and bot in the Discord Developer Portal. Put its token and the target server ID in an uncommitted `.env`, starting from `.env.example`.
2. Install it into that server with the `bot` and `applications.commands` scopes. Grant View Channels, Send Messages, and Embed Links in the channels where it will respond/post. Privileged intents and Administrator are unnecessary.
3. Run `cargo run --locked -- register` once to upsert this bot's six guild commands. Registration is explicit, never performed on reconnect/startup. Existing unrelated commands are preserved.
4. Run `cargo run --locked -- run`. Ctrl-C or SIGTERM stops the client gracefully.

The bot is scoped to `DISCORD_GUILD_ID`; it rejects interactions from other servers and DMs. Use a dedicated application to avoid command name conflicts with an existing bot.

For a shared debugging bot, set both `TEST_CHANNEL_ID` and `EXPECTED_BOT_ID`. Registration/startup verifies the token identity, and command handlers, components, and recap publishing are restricted to that one channel. Use a separate `BOT_STATE_PATH` and a clearly labeled test dataset. Existing unrelated guild commands are preserved by registration.

| Command | Behavior |
| --- | --- |
| `/leaderboard [metric] [period] [private]` | Messages, voice, WOM, or level standings. Top 10, metric/period dropdowns, Previous/Next and My Rank. Defaults to this month's messages; level defaults to all time. |
| `/rank [member] [period] [private]` | Name-only rank and activity stats. Defaults to yourself and this month. Primary rank and gap are explicitly for messages. |
| `/activity [member] [month]` | Private monthly totals and changes from the previous exported month. |
| `/rules` | Counting source, tie handling, periods, updates and commands. |
| `/setup [recap_channel] [auto_recap]` | Manage Server required. With no options, shows settings, watermark and pending deliveries. |
| `/recap [month] [publish]` | Manage Server required. Private preview by default; `publish:true` sends one recap to the configured channel. Defaults to last month. |

`period` accepts `this-month`, `last-month`, `all-time` (or `all`), and `YYYY-MM`. `month` accepts the same month shortcuts but rejects all-time. An unavailable month gives an explicit error instead of fabricated zeros. Monthly zero-activity members are unranked; lifetime standings include all imported members. Levels are lifetime only and sort by level, then recorded XP. Equal values share competition ranks (1, 1, 3); equal level and XP share a rank.

Leaderboard controls belong to the initiating user. Anyone can press My Rank for a private personal response. Custom IDs contain the state, so controls remain usable across bot restarts. There is no link back to the website.

Anyone can use **Search server members…** on the leaderboard without changing the shared board. This native Discord member picker filters server members as you type. Selecting one opens their private rank card for the board's selected period. Discord controls the names and avatars shown in its picker; rank cards use the synced display name. The picker lists the current server's members, so Lab testing has Lab's roster. Members missing from the activity export receive a clear no-data response. Older Find member buttons and display-name search results continue working until their board is refreshed.

## Data updates and XP

To read directly from the GitHub sync, set these in the uncommitted `.env`:

```dotenv
ACTIVITY_SOURCE=github
ACTIVITY_GITHUB_URL=https://api.github.com/repos/OWNER/PRIVATE-DATA-REPO/contents/leaderboards/combined-leaderboard.json?ref=main
ACTIVITY_GITHUB_TOKEN=your_token_here
ACTIVITY_REFRESH_SECONDS=60
```

The token needs repository Contents read access. GitHub mode fetches and validates the raw JSON at startup, then checks for changes in the background every 60 seconds (configurable from 15 to 3600). Conditional requests reuse unchanged data. Commands use this same cache, and their footers show the source revision and last successful check. Existing messages refresh when their controls are used.

If a refresh fails, the bot keeps the last validated snapshot in memory and labels it **Cached GitHub data**. It backs off on errors and honors GitHub retry/rate-limit headers. Automatic recaps wait for a successful refresh. Startup requires a valid fetch; GitHub mode never silently switches to a local file. Tokens and response bodies are excluded from sync logs. Use `--source local --data PATH` to explicitly select a local export for offline tests. The cache is in memory and is rebuilt after restart.

The expected JSON schema is illustrated in `examples/activity.json`: an object keyed by internal member ID, with `displayName`, `level`, `xp`, `messages`, `vcHours`, `womPoints`, `messagesByMonth`, `vcHoursByMonth`, and `womPointsByFile`. WOM monthly files are named `wom-leaderboard-M-YYYY.json`. `username` is deliberately ignored. Embeds show display names only and suppress mentions.

Replace the export atomically: write a new file in the same directory, then rename it over the old file. Mount the containing directory in Docker, rather than the individual JSON file. The bot hashes and validates the source on each request, and only replaces its parsed snapshot after validation. A malformed replacement fails requests explicitly; it does not silently present cached figures as fresh. The footer reports **source file modification time**, which is not necessarily the last activity time. Git checkout time also does not prove data freshness.

The bot is a reader of the existing trackers, not a second message/voice collector. Existing counting rules, cooldowns, AFK exclusions and WOM scoring stay with the source tracker. Monthly boundaries are inherited from that source. The export has no daily activity history, so weekly views, daily sparklines, and rank movement are intentionally unavailable.

The historical website's `100 + 50 * level` XP requirement was an estimate. XP progress is hidden by default. If the source tracker confirms a linear per-level requirement and per-level XP field, set **both** `XP_BASE` and `XP_PER_LEVEL`. The configured formula is `XP_BASE + XP_PER_LEVEL * current_level`. Impossible/overflowing progress is suppressed. A different curve should implement the `XpCurve` boundary rather than pretending this formula is correct.

## Monthly recap automation

Configure `/setup recap_channel:#activity auto_recap:true`. The bot checks once per minute, starting after 06:00 UTC on the first day of the next month. It posts the previous calendar month and will catch up after a restart within that next month. Enabling automation never backfills months completed before it was enabled.

Automatic publishing waits for an explicit completeness watermark, **bound to the exact export SHA-256**. File modification time cannot establish that a monthly export is finished. After the upstream collector has finished and you have verified its coverage, run:

```sh
cargo run --locked -- mark-complete --through 2026-11-30
```

This writes `leaderboards/watermark.json` with `completeThrough` and `sha256`. The collector can generate the same two-field JSON itself. Publish data first, watermark second, both atomically. Regenerate the watermark whenever the export changes. Do not assert completeness just because a file exists or was recently modified. Manual `/recap publish:true` allows staff to deliberately publish a finished month's available snapshot without a watermark; the recap is labeled as a source snapshot.

Delivery reservations are saved **before** sending. Successful message IDs are saved afterward. A timeout, process crash, or failed send leaves a pending reservation to prevent duplicate recaps. Inspect the target channel before recovery. If the recap was not posted, use `/setup clear_pending:YYYY-MM confirm_no_post:true`, then retry. If it was posted, leave the reservation pending to prevent reposting; its channel has the visible recap. Sent delivery records cannot be cleared through a command. Settings and reservations survive restarts, use atomic writes, and are protected by a single-process file lock.

## Future NAS / DigitalOcean deployment

The container runs as UID/GID 10001, keeps state in a persistent volume, reads the export directory read-only, exposes no ports, and makes an outbound Discord Gateway connection. This works with Docker Compose on either target. `.env` must exist before Compose commands:

```sh
cp .env.example .env
# Fill DISCORD_TOKEN and DISCORD_GUILD_ID in .env using your editor.
docker compose build
docker compose run --rm bot check
docker compose run --rm bot register
docker compose up -d
docker compose logs -f bot
```

The upstream updater should write `leaderboards/` on the host. Generate its completeness watermark on the host too, or in a separate task with writable access. The running bot only reads those files. Back up the `bot-state` volume along with the export. For a NAS bind mount in place of the named state volume, give UID/GID 10001 write access to the chosen state directory. Run one replica per state file. There is no inbound HTTP health endpoint; a running process alone is not proof that a Discord command succeeds.

Before a deployment update, record the current image ID and back up state. Retain the previous image for rollback and preserve the state volume. Validate `/leaderboard`, dropdowns, pagination, `/rank`, staff permissions, `/recap` preview, restart persistence, and a deliberately authorized test publish in a staging channel before enabling production recaps.

## Moving to a database

Implement `ActivityRepository::snapshot()` in `src/repository.rs`. It must return one consistent view containing the same member IDs and authoritative activity values, source metadata and a revision/fingerprint. Use a database read transaction so all metrics represent the same revision. A database adapter should read the existing tracker's schema directly or perform an idempotent import; it must never add repeated snapshots together. Update the single adapter wiring in `main.rs`.

If tracking later moves into this bot, use uniquely keyed activity events and daily aggregates, reconcile voice sessions across disconnects, and migrate historical totals once. Database migrations and new activity collection are separate follow-up work.

## Verification

Behavior tests cover source values for every member/month in the synthetic sample export, ties, level ordering, missing months, XP configuration, privacy/escaping, data-only responses, component ownership, command permission defaults, refresh/corruption behavior, delivery locking/restart persistence, and scheduler boundaries. CI also generates preview artifacts. Local checks do not prove Discord permissions, installation, interaction delivery, or a scheduled post in a live guild; those require the staging checks above.
