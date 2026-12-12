#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="$HOME/.cargo/bin:$PATH"
VERSION="$(awk -F'"' '/^version = / { print $2; exit }' Cargo.toml)"
ARCH="$(uname -m)"
OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
PKG_NAME="workspace-html-viewer-v${VERSION}-${OS}-${ARCH}"
STAGE_DIR="$ROOT_DIR/dist/${PKG_NAME}"

echo "[1/3] Building release binary..."
CARGO_HTTP_MULTIPLEXING=false cargo build --release

echo "[2/3] Staging portable bundle at dist/${PKG_NAME}..."
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/systemd"
cp target/release/workspace-html-viewer "$STAGE_DIR/"
cp README.md REQUIREMENTS.md "$STAGE_DIR/"

cat > "$STAGE_DIR/systemd/workspace-html.service" <<'EOF'
[Unit]
Description=Workspace HTML Viewer (Rust)
After=network.target

[Service]
Type=simple
# Update WorkingDirectory / ExecStart to where you extracted this bundle
WorkingDirectory=/opt/workspace-html-viewer
ExecStart=/opt/workspace-html-viewer/workspace-html-viewer --root /workspace --host 127.0.0.1 --port 8001 --scan-interval 60
Restart=always
RestartSec=2

[Install]
WantedBy=default.target
EOF

cat > "$STAGE_DIR/run.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec "$DIR/workspace-html-viewer" \
  --root "${WORKSPACE_ROOT:-/workspace}" \
  --host "${VIEWER_HOST:-127.0.0.1}" \
  --port "${VIEWER_PORT:-8001}" \
  --scan-interval "${SCAN_INTERVAL:-60}" \
  "$@"
EOF
chmod +x "$STAGE_DIR/run.sh"

echo "[3/3] Creating tarball..."
tar -C "$ROOT_DIR/dist" -czf "$ROOT_DIR/dist/${PKG_NAME}.tar.gz" "$PKG_NAME"
echo "Done: dist/${PKG_NAME}.tar.gz"
ls -lh "$ROOT_DIR/dist/${PKG_NAME}.tar.gz"
