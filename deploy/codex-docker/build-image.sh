#!/usr/bin/env bash
# Fast packaging script: packages prebuilt kin-gateway + kin-codex-kernel + web/dist into
# a self-contained Debian Bookworm Docker image (`vm2api-codex:latest`) and optionally exports
# a portable `.tar.gz` tarball for offline server `docker load`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
IMAGE_TAG="${1:-vm2api-codex:latest}"
EXPORT_TAR="${EXPORT_TAR:-}"

for f in \
  "$ROOT/target/release/kin-gateway" \
  "$ROOT/target/release/kin-codex-kernel" \
  "$ROOT/web/dist/index.html" \
  "$ROOT/scripts/codex-docker-entrypoint.sh"
do
  if [ ! -e "$f" ]; then
    echo "Missing required artifact: $f" >&2
    exit 1
  fi
done

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$STAGE/image-bin" "$STAGE/image-config" "$STAGE/web" "$STAGE/scripts"
cp "$ROOT/target/release/kin-gateway" "$STAGE/image-bin/kin-gateway"
cp "$ROOT/target/release/kin-codex-kernel" "$STAGE/image-bin/kin-codex-kernel"
cp -a "$ROOT/web/dist" "$STAGE/web/dist"
cp -a "$ROOT/config/." "$STAGE/image-config/"
cp -a "$ROOT/migrations" "$STAGE/migrations"
cp "$ROOT/package.json" "$ROOT/VERSION" "$ROOT/CHANGELOG.md" "$STAGE/"
cp "$ROOT/scripts/codex-docker-entrypoint.sh" "$STAGE/scripts/codex-docker-entrypoint.sh"

cat > "$STAGE/Dockerfile" <<'DOCKER'
FROM debian:bookworm-slim
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates curl postgresql-client tzdata \
  && rm -rf /var/lib/apt/lists/*
WORKDIR /opt/vm2api
COPY package.json VERSION CHANGELOG.md ./
COPY image-config/ /opt/vm2api/image-config/
COPY migrations/ /opt/vm2api/migrations/
COPY web/dist/ /opt/vm2api/web/dist/
COPY image-bin/kin-gateway /opt/vm2api/image-bin/kin-gateway
COPY image-bin/kin-codex-kernel /opt/vm2api/image-bin/kin-codex-kernel
COPY scripts/codex-docker-entrypoint.sh /usr/local/bin/vm2api-entrypoint
RUN chmod 755 /usr/local/bin/vm2api-entrypoint /opt/vm2api/image-bin/* \
  && cp -a /opt/vm2api/image-config /opt/vm2api/config \
  && mkdir -p /opt/vm2api/src/lib/db/pg \
  && ln -s /opt/vm2api/migrations /opt/vm2api/src/lib/db/pg/pg-migrations \
  && mkdir -p /opt/vm2api/vms /opt/vm2api/data /opt/vm2api/bin /opt/vm2api/share/downloads/codex-windows /opt/vm2api/store
ENV HOST=0.0.0.0 \
    PORT=8787 \
    KIN_PROJECT_ROOT=/opt/vm2api \
    KIN_DATA_DIR=/opt/vm2api/data \
    KIN_GATEWAY_BIN=/opt/vm2api/bin/kin-gateway \
    KIN_CODEX_KERNEL_BIN=/opt/vm2api/bin/kin-codex-kernel \
    VM2API_CODEX_CLIENT_AUTO_SYNC=1
EXPOSE 8787
ENTRYPOINT ["/usr/local/bin/vm2api-entrypoint"]
DOCKER

echo "==> Building Docker image $IMAGE_TAG ..."
docker build -t "$IMAGE_TAG" "$STAGE"
docker images "$IMAGE_TAG" --format 'Built {{.Repository}}:{{.Tag}} ({{.Size}})'

if [ -n "$EXPORT_TAR" ]; then
  echo "==> Exporting portable image tarball to $EXPORT_TAR ..."
  docker save "$IMAGE_TAG" | gzip -1 > "$EXPORT_TAR"
  ls -lh "$EXPORT_TAR"
fi
