# syntax=docker/dockerfile:1
FROM --platform=$BUILDPLATFORM node:22-bookworm-slim AS web-build

RUN npm install --global pnpm@10.28.0

WORKDIR /app
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY web ./web

RUN --mount=type=cache,id=paledove-pnpm,target=/pnpm/store \
    pnpm install --store-dir=/pnpm/store
RUN pnpm --filter @paledove/web build

FROM rust:1-bookworm AS server-build
ARG TARGETARCH

WORKDIR /app/server
COPY server/Cargo.toml server/Cargo.lock ./
COPY server/src ./src
COPY server/sql ./sql
COPY server/locales ./locales

RUN --mount=type=cache,id=paledove-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=paledove-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=paledove-cargo-target-${TARGETARCH},target=/app/server/target \
    cargo build --release --locked \
    && cp target/release/paledove-server /usr/local/bin/paledove-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 paledove \
    && useradd --uid 1000 --gid 1000 --home-dir /app --shell /usr/sbin/nologin paledove

ENV NODE_ENV=production \
    HOST=0.0.0.0 \
    PORT=3000 \
    WEB_DIST=/app/web/dist \
    UPLOAD_DIR=/app/server/data/uploads \
    THEME_DIR=/app/server/data/themes \
    PANEL_CERT_DIR=/app/server/certs/panel \
    AGENT_RELEASE_CACHE_DIR=/app/server/data/agent-release-cache

WORKDIR /app/server
COPY --from=server-build /usr/local/bin/paledove-server /usr/local/bin/paledove-server
COPY server/templates ./templates
COPY server/migrations ./migrations
COPY server/locales ./locales
COPY --from=web-build /app/web/dist /app/web/dist
COPY docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh

RUN mkdir -p data/uploads data/themes data/agent-release-cache certs/panel \
    && chown -R paledove:paledove data \
    && sed -i 's/\r$//' /usr/local/bin/docker-entrypoint.sh \
    && chmod 755 /usr/local/bin/docker-entrypoint.sh /usr/local/bin/paledove-server

USER paledove
EXPOSE 3000
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD ["sh", "-c", "if [ \"${RUN_API:-true}\" = \"false\" ]; then exit 0; fi; curl -fsS http://127.0.0.1:${PORT:-3000}/api/health >/dev/null"]
ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["start"]
