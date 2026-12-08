# Ratchet's app server for Fly.io. Build: fly deploy --remote-only (from the repo root).
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --bin pao

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/pao /usr/local/bin/pao
COPY data /app/data
COPY crates/pao/web /app/web
COPY deploy/fly/start.sh /start.sh
CMD ["/start.sh"]
