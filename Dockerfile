# syntax=docker/dockerfile:1
# Spectra en conteneur : un vrai Chromium, non root, bac à sable actif, aucun port ouvert (MCP sur stdio).
#   docker build -t spectra .
#   docker run -i --rm --security-opt seccomp=docker/seccomp-chrome.json spectra
# Voir docs/CONTAINER.md.

FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY runtime runtime
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p spectra-server \
 && cp target/release/spectra-server /spectra-server

FROM node:22-trixie-slim AS node

FROM debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      chromium xvfb tini ca-certificates \
      fonts-liberation fonts-dejavu-core fonts-noto-color-emoji \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --home-dir /data --no-create-home --shell /usr/sbin/nologin spectra \
 && install -d -o spectra -g spectra -m 0700 /data \
 && install -d -o spectra -g spectra /work
# Node 22 pour les recettes .mjs (Debian 13 fournit la 20, sans WebSocket global stable)
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=build /spectra-server /usr/local/bin/spectra-server
COPY --chmod=0755 docker/entrypoint.sh /usr/local/bin/spectra-entrypoint

ENV HOME=/data XDG_DATA_HOME=/data XDG_CONFIG_HOME=/tmp/config XDG_CACHE_HOME=/tmp/cache \
    SPECTRA_CONTAINER=1 SPECTRA_CHROME_PATH=/usr/bin/chromium
USER spectra
VOLUME /data
WORKDIR /work
# tini : récolte les process orphelins de Chrome et transmet SIGTERM (docker stop)
ENTRYPOINT ["tini", "--", "spectra-entrypoint"]
