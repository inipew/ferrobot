# --- Build -------------------------------------------------------------------
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY assets assets
COPY scripts scripts
COPY deploy deploy
COPY config.example.toml ./
# The caches stay on the machine that builds: after a change only Ferrobot itself compiles again.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && cp target/release/ferrobot /ferrobot

# --- Run ---------------------------------------------------------------------
FROM debian:trixie-slim
# What the commands use. The bot downloads yt-dlp and Deno itself, into data/bin, because those
# have to be kept up to date.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates tzdata \
        ffmpeg poppler-utils espeak-ng \
        tesseract-ocr tesseract-ocr-eng tesseract-ocr-ind \
    && rm -rf /var/lib/apt/lists/*

# Owned by root, so the bot cannot replace itself: a new version comes as a new image.
COPY --from=build /ferrobot /usr/local/bin/ferrobot

# /tmp is the home of any user ID, for the caches of yt-dlp and Deno.
ENV HOME=/tmp
WORKDIR /app
RUN install -d -o 1000 -g 1000 /app/data
USER 1000:1000
VOLUME /app/data

# Reads /app/config.toml and keeps everything else in /app/data.
ENTRYPOINT ["ferrobot"]
