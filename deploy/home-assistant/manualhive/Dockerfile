# syntax=docker/dockerfile:1
#
# Home Assistant App image: the main Manual Hive image (one binary with the
# web UI, PDFium, tesseract; see the Dockerfile at the repository root) plus
# a start script that turns the app options into environment variables.
#
# BUILD_FROM: since Supervisor 2026.04 it is no longer passed by default, so
# it has a default here. For a local build, build the main image first on
# the machine that builds this app (`docker build -t manualhive:latest .` in
# the repository root) or pass a published one with `--build-arg
# BUILD_FROM=ghcr.io/moritzgloeckl/manualhive:<version>`. The release workflow
# builds this file per architecture and publishes
# ghcr.io/<owner>/{amd64,aarch64}-manualhive-ha, which the app repository
# made by scripts/ha-addon-repo.sh names in config.yaml (`image:`).
ARG BUILD_FROM=manualhive:latest
FROM ${BUILD_FROM}

ARG BUILD_ARCH=amd64
ARG BUILD_VERSION=1.0.1

USER root
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
# jq reads /data/options.json (MIT). setpriv (util-linux) is in the base.
# Package versions come from the pinned Debian image of the main image.
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends jq \
    && rm -rf /var/lib/apt/lists/*

COPY run.sh /run.sh
RUN chmod 0755 /run.sh

# Ingress port (config.yaml ingress_port) and the health check's port.
ENV MANUALHIVE_PORT=8099 \
    MANUALHIVE_BIND=0.0.0.0 \
    MANUALHIVE_DATA=/config/data

LABEL io.hass.type="addon" \
      io.hass.arch="${BUILD_ARCH}" \
      io.hass.version="${BUILD_VERSION}"

WORKDIR /
# run.sh starts as root to fix folder ownership, then drops to the
# unprivileged manualhive user.
ENTRYPOINT ["/run.sh"]
CMD []
