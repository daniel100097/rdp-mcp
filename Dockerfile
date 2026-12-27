FROM rust:1-slim-trixie AS build
# For the H.264 decoder.
RUN apt-get update && apt-get install -y --no-install-recommends g++
WORKDIR /app
# Dependencies first, so that they stay cached when only src changes.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked
COPY src src
RUN touch src/main.rs && cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /app/target/release/rdp-mcp /
ENTRYPOINT ["/rdp-mcp"]
