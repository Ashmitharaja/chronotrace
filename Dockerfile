# Static ctrace binary on an empty base image (~2 MB).
#   docker build -t ctrace .  &&  docker run --rm -v "$PWD:/w" -w /w ctrace bench --verify --quick
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release -p ctrace --locked && mkdir /empty-tmp

FROM scratch
COPY --from=build /src/target/release/ctrace /ctrace
# ctrace bench and fork need a temp dir; scratch has none
COPY --from=build --chmod=1777 /empty-tmp /tmp
COPY LICENSE-MIT LICENSE-APACHE /
ENTRYPOINT ["/ctrace"]
CMD ["help"]
