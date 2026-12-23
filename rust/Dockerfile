# syntax=docker/dockerfile:1.7

ARG RUST_VERSION=1.100.1
ARG BUILD_ID=dev

FROM node:22-bookworm-slim AS web-base
ENV CI=1 \
    COREPACK_ENABLE_DOWNLOAD_PROMPT=0
RUN npm install --global pnpm@12.26.0
WORKDIR /usr/src/app
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml .pnpmfile.cjs ./

FROM web-base AS sdk
COPY ./packages/sdk/package.json ./packages/sdk/package.json
RUN --mount=type=cache,id=pnpm,target=/root/.local/share/pnpm/store \
    pnpm --filter @immich/sdk install --frozen-lockfile
COPY ./packages/sdk ./packages/sdk/
RUN --mount=type=cache,id=pnpm,target=/root/.local/share/pnpm/store \
    pnpm --filter @immich/sdk build

FROM sdk AS web
COPY ./web/package.json ./web/package.json
RUN --mount=type=cache,id=pnpm,target=/root/.local/share/pnpm/store \
    pnpm --filter immich-web install --frozen-lockfile
COPY ./i18n ./i18n/
COPY ./web ./web/
ARG BUILD_ID
ENV IMMICH_BUILD=${BUILD_ID}
RUN --mount=type=cache,id=pnpm,target=/root/.local/share/pnpm/store \
    pnpm --filter immich-web build

FROM rust:${RUST_VERSION}-trixie AS rust-deps
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates curl unzip pkg-config libssl-dev && \
    rm -rf /var/lib/apt/lists/*
WORKDIR /usr/src/app/rust
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/crates/immich-server/Cargo.toml crates/immich-server/Cargo.toml
COPY rust/crates/immich-ml/Cargo.toml crates/immich-ml/Cargo.toml
COPY rust/crates/immich-contract-check/Cargo.toml crates/immich-contract-check/Cargo.toml
COPY rust/crates/immich-migrate-pg/Cargo.toml crates/immich-migrate-pg/Cargo.toml
COPY rust/crates ./crates
COPY rust/fetch-geodata.sh ./
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    cargo fetch --locked

FROM rust-deps AS rust-builder
COPY rust/crates ./crates
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-target-${TARGETPLATFORM},target=/usr/src/app/rust/target \
    cargo build --release --locked \
      -p immich-server --bins \
      -p immich-ml --bin immich-ml \
      -p immich-migrate-pg --bin immich-migrate-pg && \
    cp target/release/immich-server \
       target/release/immich-admin \
       target/release/immich-ml \
       target/release/immich-migrate-pg \
       /usr/local/bin/

FROM debian:bookworm-slim AS geodata
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates curl unzip && \
    rm -rf /var/lib/apt/lists/*
COPY rust/fetch-geodata.sh /tmp/fetch-geodata.sh
RUN bash /tmp/fetch-geodata.sh

FROM debian:trixie-slim AS runtime
RUN apt-get update && \
    apt-get install -y --no-install-recommends \
      ca-certificates \
      curl \
      ffmpeg \
      libgomp1 \
      libstdc++6 \
      tzdata && \
    rm -rf /var/lib/apt/lists/*
WORKDIR /usr/src/app
COPY --from=web /usr/src/app/web/build /usr/src/app/web/build
COPY --from=geodata /tmp/geodata /usr/src/app/geodata
COPY --from=rust-builder /usr/local/bin/immich-server /usr/local/bin/immich-server
COPY --from=rust-builder /usr/local/bin/immich-admin /usr/local/bin/immich-admin
COPY --from=rust-builder /usr/local/bin/immich-ml /usr/local/bin/immich-ml
COPY --from=rust-builder /usr/local/bin/immich-migrate-pg /usr/local/bin/immich-migrate-pg
RUN mkdir -p /data /database /cache && \
    chown -R 1000:1000 /data /database /cache /usr/src/app

ENV IMMICH_HOST=0.0.0.0 \
    IMMICH_PORT=2283 \
    IMMICH_ENV=production \
    IMMICH_MEDIA_LOCATION=/data \
    IMMICH_DATABASE_PATH=/database/immich.db \
    IMMICH_WEB_ROOT=/usr/src/app/web/build \
    IMMICH_GEODATA_DIR=/usr/src/app/geodata \
    MACHINE_LEARNING_CACHE_FOLDER=/cache \
    MACHINE_LEARNING_OPENVINO_DEVICE=CPU \
    IMMICH_CONFIG_MACHINE_LEARNING_ENABLED=true

EXPOSE 2283
VOLUME ["/data", "/database", "/cache"]
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -fsS http://127.0.0.1:2283/api/server/ping >/dev/null || exit 1
ENTRYPOINT ["/usr/local/bin/immich-server"]

FROM rust-deps AS dev
RUN apt-get update && \
    apt-get install -y --no-install-recommends ffmpeg ca-certificates curl && \
    rm -rf /var/lib/apt/lists/*
RUN bash ./fetch-geodata.sh
WORKDIR /usr/src/app
ENV IMMICH_HOST=0.0.0.0 \
    IMMICH_PORT=2283 \
    IMMICH_MEDIA_LOCATION=/data \
    IMMICH_DATABASE_PATH=/database/immich.db \
    IMMICH_WEB_ROOT=/usr/src/app/web/build \
    IMMICH_GEODATA_DIR=/usr/src/app/rust/geodata \
    MACHINE_LEARNING_CACHE_FOLDER=/cache \
    MACHINE_LEARNING_OPENVINO_DEVICE=CPU \
    IMMICH_CONFIG_MACHINE_LEARNING_ENABLED=false
RUN mkdir -p /data /database /cache
EXPOSE 2283
VOLUME ["/data", "/database", "/cache"]
CMD ["bash", "-lc", "cd /usr/src/app/rust && cargo run -p immich-server --bin immich-server"]
