#!/bin/sh
set -eu

ROOT="${KIN_PROJECT_ROOT:-/opt/vm2api}"
mkdir -p "$ROOT/data" "$ROOT/vms" "$ROOT/bin" "$ROOT/share/downloads/codex-windows" "$ROOT/store" "$ROOT/config"

if [ -d /opt/vm2api/image-config ]; then
  for f in /opt/vm2api/image-config/*; do
    [ -f "$f" ] || continue
    base="$(basename "$f")"
    dest="$ROOT/config/$base"
    if [ "$base" = "claude-code-spec.json" ] || [ ! -f "$dest" ]; then
      cp "$f" "$dest.new"
      mv -f "$dest.new" "$dest"
    fi
  done
fi

for bin in kin-gateway kin-codex-kernel; do
  src="/opt/vm2api/image-bin/$bin"
  dest="$ROOT/bin/$bin"
  if [ -x "$src" ]; then
    cp "$src" "$dest.new"
    chmod 755 "$dest.new"
    mv -f "$dest.new" "$dest"
  fi
done

if [ -n "${DATABASE_HOST:-}" ] && command -v pg_isready >/dev/null 2>&1; then
  i=0
  while [ "$i" -lt 30 ]; do
    if pg_isready -h "${DATABASE_HOST}" -p "${DATABASE_PORT:-5432}" -U "${DATABASE_USER:-vm2api}" >/dev/null 2>&1; then
      break
    fi
    i=$((i + 1))
    sleep 1
  done
fi

: "${MALLOC_ARENA_MAX:=4}"
export MALLOC_ARENA_MAX
cd "$ROOT"
exec /opt/vm2api/image-bin/kin-gateway
