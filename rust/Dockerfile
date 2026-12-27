FROM mirror.gcr.io/library/rust:1.93-alpine3.23@sha256:4fec02de605563c297c78a31064c8335bc004fa2b0bf406b1b99441da64e2d2d AS builder

RUN apk add --no-cache build-base cmake perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo fetch --locked
ENV RUSTFLAGS="-C target-feature=+crt-static"
RUN --network=none target="$(rustc -vV | awk '/^host:/ {print $2}')" \
    && NO_PROXY=127.0.0.1 no_proxy=127.0.0.1 cargo test --locked --offline --release --target "$target" \
    && cargo build --locked --offline --release --target "$target" \
    && cp "target/$target/release/secret-loader-rest" /secret-loader-rest \
    && /secret-loader-rest --help \
    && readelf -l /secret-loader-rest > elf-headers \
    && ! grep -q INTERP elf-headers

FROM scratch AS binary
COPY --from=builder /secret-loader-rest /secret-loader-rest
