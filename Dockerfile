FROM node:24-bookworm-slim AS frontend-builder
WORKDIR /work/frontend
COPY frontend/package.json frontend/package-lock.json frontend/.npmrc ./
RUN npm ci
COPY frontend/ ./
COPY backend/assets/notifications /work/backend/assets/notifications
RUN npm test
RUN npm run build

FROM rust:1.93-bookworm AS backend-builder
WORKDIR /work
ARG APP_VERSION=v0.0.65-beta
ARG APP_COMMIT=unknown
ENV LITTLE_GATE_VERSION=${APP_VERSION} \
    LITTLE_GATE_COMMIT=${APP_COMMIT}
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config build-essential ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY backend/Cargo.toml backend/Cargo.lock backend/
COPY backend/src backend/src
COPY backend/assets backend/assets
RUN cargo build --release --locked --manifest-path backend/Cargo.toml

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ca-certificates fonts-noto-cjk tzdata wget \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --home-dir /app littlegate
WORKDIR /app
COPY --from=backend-builder /work/backend/target/release/backend /app/backend
COPY --from=frontend-builder /work/frontend/dist /app/static
COPY backend/assets/codex/LICENSE backend/assets/codex/NOTICE backend/assets/codex/README.md /app/licenses/openai-codex/
RUN mkdir -p /app/data \
    && chown -R littlegate:littlegate /app
USER littlegate
ENV LISTEN_ADDR=0.0.0.0:8080 \
    CODEX_OAUTH_CALLBACK_LISTEN_ADDR=0.0.0.0:1455 \
    STATIC_DIR=/app/static \
    DB_DSN=sqlite:///app/data/little_gate.sqlite \
    RUST_LOG=info \
    TZ=Asia/Shanghai
VOLUME ["/app/data"]
EXPOSE 8080 1455
HEALTHCHECK --interval=30s --timeout=3s --start-period=20s --retries=3 \
  CMD wget -qO- http://127.0.0.1:8080/healthz >/dev/null || exit 1
CMD ["/app/backend"]
