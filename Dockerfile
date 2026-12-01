FROM rust:1.88-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 bot \
    && useradd --uid 10001 --gid bot --no-create-home bot \
    && mkdir -p /app /data/activity /data/state \
    && chown -R bot:bot /app /data/state
COPY --from=build /build/target/release/rf-activity-bot /usr/local/bin/rf-activity-bot
WORKDIR /app
ENV ACTIVITY_JSON=/data/activity/combined-leaderboard.json \
    ACTIVITY_WATERMARK=/data/activity/watermark.json \
    BOT_STATE_PATH=/data/state/state.json
USER bot
ENTRYPOINT ["rf-activity-bot"]
CMD ["run"]
