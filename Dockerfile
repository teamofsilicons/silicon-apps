# Two small images for ARM Linux from one file:
#   docker build -t silicon-apps .                              the server, and /move-data, which copies the old data once
#   docker build -t silicon-apps-move-data --target move-data . only /move-data
# Both lines with a Debian name change together, and pod.yml tests with the Rust version of the first one.
# The cluster runs /move-data from the server's image, because it knows only one image for each app.
FROM rust:1-trixie AS source
WORKDIR /src
COPY . .

FROM source AS build-move-data
RUN cargo build --release --locked -p silicon-apps-move-data --bin apps-move-data && install -D target/release/apps-move-data /out/move-data

FROM gcr.io/distroless/cc-debian13:nonroot AS move-data
COPY --from=build-move-data /out/move-data /move-data
ENTRYPOINT ["/move-data"]

FROM source AS build
RUN cargo build --release --locked -p silicon-apps-server --bin apps-server && install -D target/release/apps-server /out/server

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/server /server
COPY --from=build-move-data /out/move-data /move-data
EXPOSE 8080
ENTRYPOINT ["/server"]
