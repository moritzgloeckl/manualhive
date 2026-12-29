# syntax=docker/dockerfile:1
#
# Manual Hive image: one binary (web UI embedded), PDFium and tesseract on
# Debian trixie-slim. The server always runs as an unprivileged user: the
# entrypoint (deploy/docker/entrypoint.sh) starts as root, hands /data to
# PUID:PGID (default 1000:1000) when needed and drops privileges; started
# with --user, it runs as that user directly.
#
#   docker build -t manualhive .
#   docker run -p 8080:8080 -v manualhive-data:/data manualhive
#   docker run -p 8080:8080 -e PUID=99 -e PGID=100 -e UMASK=022 \
#     -v /mnt/user/appdata/manualhive:/data manualhive        # Unraid
#   docker exec -u 1000:1000 <container> manualhive backup --out /data/b.zip
#     (maintenance commands as the data folder's owner; as root they refuse)
#
# Base images are pinned by tag and digest; bump both together.
# OCR languages: --build-arg TESSERACT_LANGS="eng deu fra" (Debian package
# suffixes, see `apt-cache search tesseract-ocr-`).

ARG NODE_IMAGE=node:22.23.5-trixie-slim@sha256:f0960f8dc047f358e3fb428f36ccba21732194fa5f0cac849f401e63e62fb9e6
ARG RUST_IMAGE=rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578
ARG DEBIAN_IMAGE=debian:trixie-20261123-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

# --- web UI (SvelteKit SPA, service worker, pdf.js data files) -------------
FROM ${NODE_IMAGE} AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
COPY web/stubs ./stubs
RUN npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build

# --- PDFium (bblanchon/pdfium-binaries, checksum-verified) -----------------
FROM ${DEBIAN_IMAGE} AS pdfium
# Package versions come from the pinned Debian snapshot image (DL3008).
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
COPY scripts/dev-setup.sh /src/scripts/dev-setup.sh
RUN /src/scripts/dev-setup.sh

# --- server binary (embeds web/build) --------------------------------------
FROM ${RUST_IMAGE} AS server
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY --from=web /src/web/build ./web/build
COPY scripts/third-party-licenses.sh ./scripts/third-party-licenses.sh
# Symbols stripped (about 20 MB less; panics still print, without function
# names), as in the release tarball (scripts/release-tarball.sh).
RUN CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release --locked --bin manualhive \
    && install -m 0755 target/release/manualhive /usr/local/bin/manualhive \
    && scripts/third-party-licenses.sh --out /usr/local/share/THIRD_PARTY_LICENSES

# --- runtime ----------------------------------------------------------------
FROM ${DEBIAN_IMAGE}
ARG TESSERACT_LANGS="eng deu fra ita spa nld"
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
# ca-certificates: TLS roots for URL import. tesseract: OCR of scans.
# Package versions come from the pinned Debian snapshot image (DL3008).
# hadolint ignore=DL3008
RUN langs=(); for l in ${TESSERACT_LANGS}; do langs+=("tesseract-ocr-$l"); done \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tesseract-ocr "${langs[@]}" \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 1000 manualhive \
    && useradd --system --uid 1000 --gid manualhive --home-dir /data --no-create-home \
       --shell /usr/sbin/nologin manualhive \
    && mkdir -p /data \
    && chown manualhive:manualhive /data \
    && chmod 0700 /data

COPY --from=pdfium /src/.deps/pdfium/lib/libpdfium.so /usr/local/lib/libpdfium.so
COPY --from=pdfium /src/.deps/pdfium/LICENSE /licenses/pdfium/LICENSE
COPY --from=web /src/web/node_modules/pdfjs-dist/LICENSE /licenses/pdfjs/LICENSE
COPY --from=web /src/web/build/THIRD_PARTY_LICENSES.txt /licenses/web/THIRD_PARTY_LICENSES.txt
COPY LICENSE /licenses/manualhive/LICENSE
COPY --from=server /usr/local/share/THIRD_PARTY_LICENSES /licenses/rust-crates/THIRD_PARTY_LICENSES
COPY --from=server /usr/local/bin/manualhive /usr/local/bin/manualhive
COPY --chmod=0755 deploy/docker/entrypoint.sh /usr/local/bin/manualhive-entrypoint

# GLIBC_TUNABLES: a fixed mmap threshold and two malloc arenas keep idle
# and peak memory low (the same as MALLOC_ARENA_MAX=2; the binary
# would otherwise restart itself once to set it; see `manualhive --help`).
ENV MANUALHIVE_DATA=/data \
    MANUALHIVE_BIND=0.0.0.0 \
    MANUALHIVE_PORT=8080 \
    MANUALHIVE_PDFIUM=/usr/local/lib/libpdfium.so \
    GLIBC_TUNABLES=glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8080
# `manualhive health` GETs /api/health on MANUALHIVE_BIND/PORT (no curl
# needed). As root (the default user) it drops to nobody first; started
# with --user or rootless, setpriv would fail, so it runs directly.
HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 \
    CMD ["/bin/sh", "-c", "if [ \"$(id -u)\" = 0 ]; then exec setpriv --reuid=65534 --regid=65534 --clear-groups -- /usr/local/bin/manualhive health; else exec /usr/local/bin/manualhive health; fi"]
# Starts as root only to set up /data, then runs the server as PUID:PGID
# (setpriv from util-linux, part of the base image).
ENTRYPOINT ["/usr/local/bin/manualhive-entrypoint"]
CMD ["serve"]
