# Ratchet's app server for Fly.io. Build: fly deploy --remote-only (from the repo root).
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --bin pao

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
ADD https://github.com/benbjohnson/litestream/releases/download/v0.3.13/litestream-v0.3.13-linux-amd64.tar.gz /tmp/litestream.tar.gz
RUN tar -C /usr/local/bin -xzf /tmp/litestream.tar.gz litestream && rm /tmp/litestream.tar.gz
COPY deploy/fly/litestream.yml /etc/litestream.yml
WORKDIR /app
COPY --from=build /src/target/release/pao /usr/local/bin/pao
COPY data /app/data
COPY crates/pao/web /app/web
COPY deploy/fly/start.sh /start.sh
CMD ["/start.sh"]
