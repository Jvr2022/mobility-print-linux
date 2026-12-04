FROM rust:1.97-slim-bookworm

RUN apt-get update \
    && apt-get install -y --no-install-recommends dpkg-dev libcups2-dev libfontconfig1-dev libglib2.0-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*

ENV CARGO_HOME=/tmp/cargo \
    CARGO_TARGET_DIR=/tmp/target
WORKDIR /src
