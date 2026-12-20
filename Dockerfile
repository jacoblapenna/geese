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
# No certificate store here: peers read each other over plain HTTP
# inside the tunnel, where the key is the check. An image whose peer
# reaches something over https adds one below.
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS base
RUN apt-get update \
 && apt-get install -y --no-install-recommends wireguard-tools iproute2 \
 && rm -rf /var/lib/apt/lists/*

# For tests/tunnel only, and built only when asked for by name.
FROM base AS tunnel-test
COPY --from=build /out/tunnel_pair /usr/local/bin/tunnel_pair
ENTRYPOINT ["tunnel_pair"]

# A model peer or a service peer that runs in a container on the user's
# own machine, with its page carried to a port Docker can publish: see
# docker/standin. A service peer run from this one has an MCP server
# that needs no runtime of its own. ca-certificates is for what such a
# peer reaches over https: a model's API, or the registry a server's
# package comes from.
FROM base AS standin
RUN apt-get update \
 && apt-get install -y --no-install-recommends socat ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/geese /usr/local/bin/geese
COPY docker/standin /usr/local/bin/standin
ENTRYPOINT ["standin"]

# The same, for an MCP server that is a package from npm: Node, with npm
# and npx, taken from Node's own image, pinned by digest.
FROM standin AS standin-node
COPY --from=node:22-bookworm-slim@sha256:c88745c2d38bc82ba20d2bdfdb18423b1d2b8968dbcfc6dbae140044ed14b31e \
    /usr/local/bin/node /usr/local/bin/node
COPY --from=node:22-bookworm-slim@sha256:c88745c2d38bc82ba20d2bdfdb18423b1d2b8968dbcfc6dbae140044ed14b31e \
    /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx

# The same, for an MCP server that is a package from PyPI: Debian's
# Python, and uv to fetch and run the package, pinned by digest.
FROM standin AS standin-python
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3 \
 && rm -rf /var/lib/apt/lists/*
COPY --from=ghcr.io/astral-sh/uv:0.11.13@sha256:841c8e6fe30a8b07b4478d12d0c608cba6de66102d29d65d1cc423af86051563 \
    /uv /uvx /usr/local/bin/

# For tests/install and tests/app only, and built only when asked for by
# name: the peer as it runs in a container on the user's machine, with
# the stand-in MCP server for its service peer to run, and curl to ask
# the dashboard from inside the user's peer.
FROM standin AS install-test
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/standin-mcp /usr/local/bin/
ENTRYPOINT ["geese"]

# The peer: the last stage, so a plain `docker build` makes this one.
#
# It runs as root, because `ip` and `wg` configure a network interface
# and `ip` gives up its capabilities when it is not root. Run it with
# every capability dropped but NET_ADMIN, as tests/tunnel/compose.yml
# does: root in name, with one privilege.
FROM base AS peer
# for a model's API or an MCP server reached over https
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/geese /usr/local/bin/geese
ENTRYPOINT ["geese"]
