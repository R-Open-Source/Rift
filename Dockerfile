# syntax=docker/dockerfile:1
FROM rust:1-slim-bookworm AS builder
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY vendor/vt100 vendor/vt100
COPY server server
RUN cargo build --release --locked -p rift-server --bin rift-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* && install -d -m 0700 -o 10001 -g 10001 /data
COPY --from=builder /src/target/release/rift-server /usr/local/bin/rift-server
COPY LICENSE /usr/share/doc/rift-server/LICENSE
COPY vendor/vt100/LICENSE /usr/share/doc/rift-server/vt100.txt
ENV RIFT_SERVER_BIND=0.0.0.0:8787 RIFT_SERVER_DATA=/data
USER 10001:10001
EXPOSE 8787/tcp 8787/udp
HEALTHCHECK --interval=15s --timeout=5s --start-period=5s --retries=4 CMD ["rift-server","health"]
ENTRYPOINT ["rift-server"]
CMD ["serve"]
