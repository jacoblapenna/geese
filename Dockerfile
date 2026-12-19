# The image every Geese peer runs from: the `geese` binary, and the two
# programs it drives to keep its WireGuard interface (`wg` and `ip`).
#
# Both base images are pinned by digest. The Rust toolchain is the one
# rust-toolchain.toml names, whatever the build image ships.

FROM rust:1.100.1-slim-bookworm@sha256:2894403668800b13e1f4fb1bc7ef3e24698c7521f25881f689eca511ee1a961e AS build
WORKDIR /src
COPY . .
# What cargo downloads and compiles is kept between builds, outside the
# image. The binaries are copied out of the cache to where the next stages
# find them.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p geese --bin geese --bin standin-mcp --example tunnel_pair \
 && mkdir /out \
 && cp target/release/geese target/release/standin-mcp target/release/examples/tunnel_pair /out/

# What every peer needs beside the binary. The packages are Bookworm's
# as they stand on the day of the build, on purpose: a rebuild picks up
# Debian's security fixes. The base image is what is pinned.
#
# ca-certificates: FastATP's HTTP client will not start without a
# certificate store, even to read a peer over plain HTTP inside the tunnel.
# A peer that reaches a service over https needs it anyway.
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS base
RUN apt-get update \
 && apt-get install -y --no-install-recommends wireguard-tools iproute2 ca-certificates \
 && rm -rf /var/lib/apt/lists/*

# For tests/tunnel only, and built only when asked for by name.
FROM base AS tunnel-test
COPY --from=build /out/tunnel_pair /usr/local/bin/tunnel_pair
ENTRYPOINT ["tunnel_pair"]

# For tests/install and tests/app only, and built only when asked for by
# name: the peer, with the stand-in MCP server for its service peer to
# run, curl to ask the dashboard from inside the user's peer, and socat
# to carry a container's port to a peer's page (see tests/app/compose.yml).
FROM base AS install-test
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl socat \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/geese /out/standin-mcp /usr/local/bin/
ENTRYPOINT ["geese"]

# The peer: the last stage, so a plain `docker build` makes this one.
#
# It runs as root, because `ip` and `wg` configure a network interface
# and `ip` gives up its capabilities when it is not root. Run it with
# every capability dropped but NET_ADMIN, as tests/tunnel/compose.yml
# does: root in name, with one privilege.
FROM base AS peer
COPY --from=build /out/geese /usr/local/bin/geese
ENTRYPOINT ["geese"]
