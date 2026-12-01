# Multi-architecture OCI Containerfile for `scripts/sync-builtins.py --container`.
#
# Pulls official upstream toolchains for every language kndo analyzes so catalog
# refreshes are 100% reproducible across developer laptops and GitHub Actions
# without installing 7 language toolchains on the host.
#
# Build and run via:
#   python3 scripts/sync-builtins.py --container
# (uses Podman by default, falling back to Docker if Podman is unavailable).

FROM docker.io/library/rust:latest AS rust-stage
RUN rustup component add rust-src

FROM docker.io/library/node:lts AS node-stage
RUN npm install -g typescript

FROM docker.io/library/golang:latest AS go-stage

FROM docker.io/library/eclipse-temurin:latest AS java-stage

FROM ghcr.io/astral-sh/uv:latest AS uv-stage

FROM docker.io/library/swift:latest

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl unzip \
    && rm -rf /var/lib/apt/lists/*

# Official Go, JDK, Rust (+ rust-src), Node + TypeScript, and uv toolchains.
COPY --from=go-stage /usr/local/go /usr/local/go
COPY --from=java-stage /opt/java/openjdk /opt/java/openjdk
COPY --from=rust-stage /usr/local/rustup /usr/local/rustup
COPY --from=rust-stage /usr/local/cargo /usr/local/cargo
COPY --from=node-stage /usr/local/bin/node /usr/local/bin/node
COPY --from=node-stage /usr/local/lib/node_modules /usr/local/lib/node_modules
COPY --from=uv-stage /uv /usr/local/bin/uv

RUN ln -sf /usr/local/lib/node_modules/typescript/bin/tsc /usr/local/bin/tsc

# Latest stable CPython (isolated under /opt/python, always >= 3.12 with sys.stdlib_module_names).
ENV UV_PYTHON_INSTALL_DIR=/opt/python
RUN uv python install --default --preview-features python-install-default 3 \
    && ln -sf "$(uv python find 3)" /usr/local/bin/python3

# Latest official Kotlin compiler release from JetBrains (architecture-independent JVM zip).
RUN set -eu; \
    url="$(curl -fsSL https://api.github.com/repos/JetBrains/kotlin/releases/latest \
      | python3 -c "import json,sys; assets=json.load(sys.stdin)['assets']; print(next(a['browser_download_url'] for a in assets if a['name'].startswith('kotlin-compiler-') and a['name'].endswith('.zip')))")"; \
    curl -fsSL "$url" -o /tmp/kotlin.zip; \
    unzip -q /tmp/kotlin.zip -d /opt; \
    rm -f /tmp/kotlin.zip

ENV JAVA_HOME=/opt/java/openjdk \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH="/opt/kotlinc/bin:/opt/java/openjdk/bin:/usr/local/go/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin"

WORKDIR /work
ENTRYPOINT ["python3", "scripts/sync-builtins.py"]
