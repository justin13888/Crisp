# The web client as static files. Build context must be the repo root (the
# engine is built from core/ and wasm/).
#   podman build -f client/Dockerfile .     # or: just image-web
#
# Base image policy: a tag and its digest, as in server/Dockerfile. The names
# are fully qualified because podman resolves `oven/bun` only by asking.

# --- The engine: crisp-wasm, built as `just wasm` builds it ---
FROM docker.io/library/rust:1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS engine
WORKDIR /workspace
RUN rustup target add wasm32-unknown-unknown

# Before the sources, so only a Cargo.lock change reinstalls it. The version
# must be the one the wasm-bindgen crate is locked at.
COPY Cargo.toml Cargo.lock ./
RUN version=$(grep -A1 '^name = "wasm-bindgen"$' Cargo.lock | sed -n 's/^version = "\(.*\)"/\1/p') \
    && cargo install wasm-bindgen-cli --version "$version" --locked

# Cargo loads every workspace member's manifest, so the members that are not
# built are present as manifests with stub crate roots.
COPY server/Cargo.toml server/Cargo.toml
COPY mcp/Cargo.toml mcp/Cargo.toml
COPY tools/ingredients/Cargo.toml tools/ingredients/Cargo.toml
RUN mkdir -p server/src mcp/src tools/ingredients/src \
    && touch server/src/lib.rs mcp/src/lib.rs \
    && for crate in server mcp tools/ingredients; do echo 'fn main() {}' > "$crate/src/main.rs"; done

COPY spec/ingredients/ spec/ingredients/
COPY spec/openapi.json spec/openapi.json
COPY core/ core/
COPY wasm/ wasm/
RUN cargo build --locked -p crisp-wasm --target wasm32-unknown-unknown --profile wasm-release \
    && wasm-bindgen --target web --out-dir /crisp-wasm --out-name crisp \
        target/wasm32-unknown-unknown/wasm-release/crisp_wasm.wasm

# --- The web app ---
FROM docker.io/oven/bun:1-slim@sha256:87bb0c95059d336a4f0eeb75385e4035a6027e7323ac0d91587c2fa83e44123d AS app
WORKDIR /workspace/client
COPY client/package.json client/bun.lock ./
RUN bun install --frozen-lockfile
COPY client/ ./
COPY --from=engine /crisp-wasm/ public/crisp-wasm/
RUN bun run build

# --- The static server ---
FROM docker.io/library/nginx:stable-alpine@sha256:83cc137be6094da4a311e2882a048eb15d463ff06250f4c05dd611d27468bdce
COPY client/nginx.conf /etc/nginx/nginx.conf
COPY --from=app /workspace/client/dist/ /srv/crisp/
# The image's nginx user, as a number so a pod's `runAsNonRoot: true` can
# verify it.
USER 101
EXPOSE 8080
# Skips the base image's entrypoint, which edits configuration at startup.
ENTRYPOINT ["nginx", "-g", "daemon off;"]
