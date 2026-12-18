# Stage 1: build the SolidJS frontend
FROM node:22-alpine AS frontend-builder

WORKDIR /build

COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci

COPY frontend/ ./
RUN npm run build


# Stage 2: build the Rust backend
FROM rust:1-slim-trixie AS backend-builder

WORKDIR /build

# dependencies first, so they stay cached while only src/ changes
COPY backend/Cargo.toml backend/Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY backend/src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked


# Stage 3: runtime: one static-ish binary plus the frontend, no toolchain
FROM debian:trixie-slim AS runtime

# Pull in Debian security updates newer than the base image. The build arg
# busts the layer cache (CI and `make build` pass today's date), so a rebuild
# never reuses a stale upgrade layer; changing it doesn't touch the
# cached builder stages above.
ARG APT_UPGRADE_DATE=unset
RUN echo "apt upgrade: ${APT_UPGRADE_DATE}" \
    && apt-get update \
    && apt-get upgrade -y --no-install-recommends \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=backend-builder /build/target/release/timelock-service /usr/local/bin/timelock-service
COPY --from=frontend-builder /build/dist /app/static

RUN mkdir -p /app/data

ENV HOST=0.0.0.0 \
    PORT=8000 \
    STATIC_DIR=/app/static

EXPOSE 8000

CMD ["timelock-service"]
