# Ratchet's app server for Fly.io. Build: fly deploy --remote-only (from the repo root).
# Litestream from source: the Go checksum database verifies the module (no release checksums).
FROM golang:1.22-bookworm AS litestream
RUN CGO_ENABLED=1 go install github.com/benbjohnson/litestream/cmd/litestream@v0.3.13

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --bin pao

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=litestream /go/bin/litestream /usr/local/bin/litestream
COPY deploy/fly/litestream.yml /etc/litestream.yml
WORKDIR /app
COPY --from=build /src/target/release/pao /usr/local/bin/pao
COPY data /app/data
COPY crates/pao/web /app/web
COPY deploy/fly/start.sh /start.sh
CMD ["/start.sh"]
