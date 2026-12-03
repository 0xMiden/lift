FROM rust:1.99.1-bookworm AS build

# Use Gateway's indexer with the same block decoder as the LIFT node and SDK.
ADD https://github.com/gateway-fm/midenscan-indexer.git#1578b0e6c9463ce9106cc05d65c140d48eaa4dbf /src/
WORKDIR /src
# node-next.patch changes gateway-fm/midenscan-indexer, whose LICENSE goes into the image below,
# to decode the blocks of the node revision this repository pins.
COPY .cargo .cargo
COPY deps/protocol deps/protocol
COPY explorer/node-next.patch explorer/Cargo.lock /tmp/
RUN git apply /tmp/node-next.patch && cp /tmp/Cargo.lock Cargo.lock

ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,id=drex-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=drex-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=drex-target,target=/src/target,sharing=locked \
    cargo build --locked --release && cp target/release/midenscan-indexer /usr/local/bin/

FROM debian:bookworm-slim
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /usr/local/bin/midenscan-indexer /usr/local/bin/
COPY --from=build /src/LICENSE /usr/share/doc/midenscan-indexer/copyright
USER 65534:65534
ENTRYPOINT ["midenscan-indexer"]
