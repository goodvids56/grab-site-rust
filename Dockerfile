# syntax=docker/dockerfile:1

# ---- build stage ----
FROM rust:1-slim-trixie AS build

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY assets ./assets
COPY ignore_sets ./ignore_sets
RUN cargo build --release --locked \
 && mkdir /out \
 && cp target/release/grab-site target/release/gs-server target/release/gs-dump-urls target/release/gs-ia-upload /out/

# ---- runtime stage ----
FROM debian:trixie-slim

LABEL org.opencontainers.image.title="grab-site" \
      org.opencontainers.image.description="The archivist's web crawler: WARC output, dashboard for all crawls, dynamic ignore patterns" \
      org.opencontainers.image.source="https://github.com/goodvids56/grab-site-rust" \
      org.opencontainers.image.licenses="MIT"

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 1000 grabsite \
 && mkdir /data && chown grabsite:grabsite /data

COPY --from=build /out/ /usr/local/bin/
ENV GRAB_SITE_INTERFACE=0.0.0.0

USER grabsite
# Crawl directories (WARCs, wpull.db, control files) are created here.
WORKDIR /data
VOLUME /data

# gs-server dashboard / WebSocket port
EXPOSE 29000

# Run the dashboard with: docker run --entrypoint gs-server ...
ENTRYPOINT ["grab-site"]
CMD ["--help"]
