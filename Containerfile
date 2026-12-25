FROM rust:1.100-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs \
    && : > src/lib.rs \
    && cargo build --locked --release \
    && rm -rf src
COPY src ./src
RUN find src -type f -exec touch {} + && cargo build --locked --release

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /etc/sd-ticket-escalator /var/lib/sd-ticket-escalator \
    && chown 65532:65532 /var/lib/sd-ticket-escalator
COPY --from=builder /src/target/release/sd-ticket-escalator /usr/local/bin/sd-ticket-escalator
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/sd-ticket-escalator"]
