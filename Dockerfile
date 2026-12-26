# Two small images for ARM Linux from one file:
#   docker build -t silicon-apps .                              the server
#   docker build -t silicon-apps-move-data --target move-data . copies the old data, runs once
# The move is not in the server's image: it needs the old folder and is over after one day.
FROM rust:1.98-bookworm AS source
WORKDIR /src
COPY . .

FROM source AS build-move-data
RUN cargo build --release --locked -p silicon-apps-move-data --bin apps-move-data && install -D target/release/apps-move-data /out/move-data

FROM gcr.io/distroless/cc-debian12:nonroot AS move-data
COPY --from=build-move-data /out/move-data /move-data
ENTRYPOINT ["/move-data"]

FROM source AS build
RUN cargo build --release --locked -p silicon-apps-server --bin apps-server && install -D target/release/apps-server /out/server

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /out/server /server
EXPOSE 8080
ENTRYPOINT ["/server"]
