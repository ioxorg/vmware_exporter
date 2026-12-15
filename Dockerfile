# syntax=docker/dockerfile:1
FROM rust:alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p vmware-exporter \
    && cp target/release/vmware_exporter /vmware_exporter

FROM scratch
LABEL org.opencontainers.image.title="vmware_exporter" \
      org.opencontainers.image.authors="Alireza <ioxorg@pm.me>" \
      maintainer="Alireza <ioxorg@pm.me>" \
      org.opencontainers.image.description="Prometheus exporter for VMware vCenter and ESXi (Rust rewrite)" \
      org.opencontainers.image.licenses="BSD-3-Clause"
COPY --from=build /vmware_exporter /vmware_exporter
USER 65534:65534
EXPOSE 9272
ENTRYPOINT ["/vmware_exporter"]
