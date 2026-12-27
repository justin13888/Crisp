# Crisp monorepo task runner.
# `just` searches parent directories, so these recipes run from anywhere in the repo.

# --- Development ---

# Start PostgreSQL via Docker Compose, then run the server with env from server/.env.
dev:
    #!/usr/bin/env bash
    set -euo pipefail
    docker compose up postgres -d --wait
    set -a && source server/.env && set +a
    cargo run -p crisp-server

# --- Rust workspace (core + server + wasm) ---

# Format all Rust code
format:
    cargo fmt

# Check Rust formatting without modifying files
format-check:
    cargo fmt --check

# Lint the whole workspace
lint:
    cargo clippy --workspace --all-targets -- -D warnings

# Lint and auto-fix
lint-fix:
    cargo clippy --workspace --all-targets --fix --allow-dirty --allow-staged

# Run all workspace tests
test:
    cargo test --workspace

# Needs cargo-deny (`cargo install cargo-deny --locked`) and network access, for
# the advisory database. deny.toml holds the exceptions.
# Check Cargo.lock against the RustSec advisory database
advisories:
    cargo deny --locked --workspace check --hide-inclusion-graph advisories

# Check every package file against its line threshold and the shrinking baseline
file-size:
    python3 -B scripts/check-file-size.py

# Test the file-size, manifest, and Dockerfile gates themselves
file-size-test:
    python3 -B -m unittest discover -s scripts

# Run tests with a coverage report
coverage:
    cargo llvm-cov --workspace --lcov --output-path lcov.info

# Needs cargo-mutants (`cargo install cargo-mutants`). Covers committed,
# uncommitted, and untracked (not git-ignored) changes; results land in
# mutants.out/ and a missed mutant fails.
# Mutation-test the Rust lines changed since the merge base with `base`
mutants base="origin/master" *args="":
    #!/usr/bin/env bash
    set -euo pipefail
    diff=$(mktemp)
    trap 'rm -f "$diff"' EXIT
    git diff "$(git merge-base {{base}} HEAD)" -- '*.rs' > "$diff"
    # `git diff` omits untracked files; add each new one as a whole-file diff.
    # `git diff --no-index` exits 1 when the files differ, which they always do.
    git ls-files --others --exclude-standard -z -- '*.rs' |
        while IFS= read -r -d '' file; do
            git diff --no-index -- /dev/null "$file" >> "$diff" || [ $? -eq 1 ]
        done
    if [ ! -s "$diff" ]; then
        echo "No Rust changes since {{base}}: nothing to mutate."
        exit 0
    fi
    # crisp-smoke is itself a test, which only `just smoke` runs.
    cargo mutants --workspace --exclude 'tools/smoke/**' --in-diff "$diff" {{args}}

# Build the client engine (crisp-wasm) and its TypeScript declarations.
# Needs `rustup target add wasm32-unknown-unknown` and wasm-bindgen-cli at the
# version pinned in Cargo.lock (`cargo install wasm-bindgen-cli --version <v>`).
wasm:
    cargo build -p crisp-wasm --target wasm32-unknown-unknown --profile wasm-release
    wasm-bindgen --target web --out-dir client/public/crisp-wasm --out-name crisp \
        "{{env("CARGO_TARGET_DIR", "target")}}/wasm32-unknown-unknown/wasm-release/crisp_wasm.wasm"
    # The committed copy drops wasm-bindgen's internal closure exports from
    # `InitOutput`: their names embed crate hashes that change with the rustc
    # version, and nothing in the client uses them. The built copy in
    # client/public/crisp-wasm keeps them.
    grep -vE '^ *readonly wasm_bindgen_[0-9a-f]+___' client/public/crisp-wasm/crisp.d.ts \
        > client/src/generated/crisp.d.ts

# Run the crisp-wasm tests under Node
wasm-test:
    cargo test -p crisp-wasm --target wasm32-unknown-unknown

# --- Container images (podman, or docker with CONTAINER_ENGINE=docker) ---

container_engine := env("CONTAINER_ENGINE", "podman")

# Check that every Dockerfile pins its base images by digest
dockerfiles-check:
    python3 -B scripts/check_dockerfiles.py

# Build the crisp-server image
image-server:
    {{container_engine}} build -t crisp-server -f server/Dockerfile .

# Build the crisp-web image: the client engine, the web app, and its server
image-web:
    {{container_engine}} build -t crisp-web -f client/Dockerfile .

# Needs `bun install` in client/ (the expected policy is read from its config).
# Check the built crisp-web image's headers, fallback, user, and read-only root
image-web-check:
    CONTAINER_ENGINE={{container_engine}} scripts/check-web-image.sh crisp-web

# Builds an image of the context itself from a scratch tree with planted files,
# so nothing is written to the checkout and no real secret is needed.
# Check that .dockerignore keeps secrets and build output out of the context
image-context-check:
    #!/usr/bin/env bash
    set -euo pipefail
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    plant() {
        for path in "$@"; do
            mkdir -p "$work/context/$(dirname "$path")"
            echo planted > "$work/context/$path"
        done
    }
    sent=(Cargo.toml client/src/main.tsx core/src/lib.rs server/src/main.rs
        spec/openapi.json wasm/src/lib.rs)
    plant "${sent[@]}"
    # At the root, where only named paths are sent.
    plant .env .git/config identity.crispkey target/debug/crisp-server \
        deploy/secret.yaml mcp/src/main.rs spec/README.md
    # Inside the directories that are sent.
    plant server/.env server/.env.local client/.env client/.env.production \
        core/identity.crispkey server/config/tls.key server/config/tls.pem \
        core/target/debug/x wasm/mutants.out/log server/mutants.out.old/log \
        client/node_modules/x/index.js client/.stryker-tmp/x client/dist/index.html \
        client/public/crisp-wasm/crisp.js client/reports/x client/coverage/x \
        client/playwright-report/x client/blob-report/x client/test-results/x
    cp .dockerignore "$work/context/"
    printf 'FROM scratch\nCOPY . /\n' > "$work/Dockerfile"
    {{container_engine}} build -q -o "type=local,dest=$work/out" -f "$work/Dockerfile" "$work/context"
    diff <(printf '%s\n' "${sent[@]}" | sort) <(cd "$work/out" && find . -type f | sed 's|^\./||' | sort)
    echo "The build context holds only what .dockerignore names."

# --- Kubernetes manifests (deploy/) ---

# Needs only the container engine and network access, for the schemas. Name
# overlays of your own to check them too (`just manifests-check deploy/overlays/mine`).
# Render and validate every supported combination of the manifests
manifests-check *overlays="":
    CONTAINER_ENGINE={{container_engine}} python3 -B scripts/check_manifests.py {{overlays}}

# --- The whole stack ---

# Both images, PostgreSQL, a mock OIDC provider, and the real crisp-mcp, on
# loopback only and removed afterwards (scripts/smoke.sh).
# Build the images, run the whole stack, and drive it as its users would
smoke: image-server image-web smoke-run

# The same with the images there are
smoke-run:
    CONTAINER_ENGINE={{container_engine}} scripts/smoke.sh

# --- Generated artifacts ---

# Regenerate spec/openapi.json from the server's routes
openapi:
    UPDATE_OPENAPI=1 cargo test -p crisp-server --test openapi

# Regenerate the compliance suite in spec/compliance/
compliance:
    CRISP_UPDATE_COMPLIANCE=1 cargo test -p crisp-core the_published_compliance_suite

# Fetch the ingredient-index sources pinned in tools/ingredients/rules/rules.toml
# into target/ingredients-cache/ (the importer verifies their SHA-256).
ingredients-fetch:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p target/ingredients-cache
    cargo run -q -p crisp-ingredients -- sources | while read -r url file sha; do
        dest="target/ingredients-cache/$file"
        # Refetch when the file is missing or no longer matches its pin.
        if ! echo "$sha  $dest" | sha256sum --check --status 2>/dev/null; then
            # Download beside the target and move it into place only when
            # complete, so an interrupted fetch never leaves a partial file.
            curl -sSfL --retry 3 -o "$dest.part" "$url"
            mv "$dest.part" "$dest"
        fi
    done

# Regenerate the ingredient index in spec/ingredients/ (docs/ingredient-index.md)
ingredients: ingredients-fetch
    cargo run -q --release -p crisp-ingredients -- generate

# Fail if spec/ingredients/ is not what the pinned sources and rules produce
ingredients-check: ingredients-fetch
    cargo run -q --release -p crisp-ingredients -- check
