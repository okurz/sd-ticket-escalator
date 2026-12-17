FROM rust:1.100-slim-bookworm AS builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /etc/sd-ticket-escalator /var/lib/sd-ticket-escalator \
    && chown 65532:65532 /var/lib/sd-ticket-escalator
COPY --from=builder /src/target/release/sd-ticket-escalator /usr/local/bin/sd-ticket-escalator
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/sd-ticket-escalator"]
