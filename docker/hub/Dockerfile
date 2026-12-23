# The NasDedup hub for the Synology DS920+ (linux/amd64). Build from the repo root:
#   docker build -f docker/hub/Dockerfile -t nasdedup-hub .
# One program: the hub, which also scans the shares it is given. CI builds it, runs it with
# docker/compose.yml and publishes it as ghcr.io/danifunker/nasdedup-hub.
FROM rust:1-bookworm AS build
ARG RELEASE_VERSION
ENV RELEASE_VERSION=${RELEASE_VERSION}
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p nasdedup-hub

FROM debian:bookworm-slim
LABEL org.opencontainers.image.source=https://github.com/danifunker/NasDedup-rs \
      org.opencontainers.image.description="NasDedup hub: finds duplicate files on the NAS it runs on" \
      org.opencontainers.image.licenses=AGPL-3.0
COPY --from=build /src/target/release/nasdedup-hub /usr/local/bin/
# Where the program that opens archives is shut in on a kernel without seccomp, as Synology's.
RUN mkdir -p -m 755 /var/empty
# The hub's data: the index of its own shares, and the central one.
VOLUME /data
ENV NASDEDUP_HUB_DB=/data/hub.db \
    NASDEDUP_DB=/data/nas-agent.db \
    SQLITE_TMPDIR=/data
ENTRYPOINT ["nasdedup-hub"]
CMD ["serve", "--shares=/shares", "--quick", "--compare", "--report=/data/report"]
