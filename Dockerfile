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
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p geese --bin geese --example tunnel_pair \
 && mkdir /out \
 && cp target/release/geese target/release/examples/tunnel_pair /out/

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS peer
# ca-certificates: FastATP's HTTP client will not start without a
# certificate store, even to read a peer over plain HTTP inside the tunnel.
# A peer that reaches a service over https needs it anyway.
RUN apt-get update \
 && apt-get install -y --no-install-recommends wireguard-tools iproute2 ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/geese /usr/local/bin/geese
ENTRYPOINT ["geese"]

# For tests/tunnel only: the peer image with the test's own program.
FROM peer AS tunnel-test
COPY --from=build /out/tunnel_pair /usr/local/bin/tunnel_pair
ENTRYPOINT ["tunnel_pair"]
