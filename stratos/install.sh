#!/usr/bin/env bash
# install.sh —— 编译并安装 STRATOS（纯 Rust CLI `stratos` + 原生桌面控制台 `stratos-ui` + 桌面启动器）
set -euo pipefail

STRATOS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HUB_ROOT="$(cd "$STRATOS_DIR/.." && pwd)"
BIN_DIR="${XDG_BIN_HOME:-${HOME}/.local/bin}"
DATA_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}"
APP_DIR="${DATA_DIR}/applications"
ICON_DIR="${DATA_DIR}/icons/hicolor/256x256/apps"

DEVBOX=""
if [[ -n "${DEVBOX_BIN:-}" && -x "${DEVBOX_BIN}" ]]; then
  DEVBOX="${DEVBOX_BIN}"
elif command -v devbox >/dev/null 2>&1; then
  DEVBOX="$(command -v devbox)"
elif [[ -x "${HOME}/.local/bin/devbox" ]]; then
  DEVBOX="${HOME}/.local/bin/devbox"
fi

if [[ -n "$DEVBOX" ]]; then
  BUILD_CMD=("$DEVBOX" release --workspace)
  TARGET_DIR="$(cd "$STRATOS_DIR" && "$DEVBOX" path)/release"
else
  BUILD_CMD=(cargo build --release --workspace)
  TARGET_DIR="$STRATOS_DIR/target/release"
fi

if [[ "${1:-}" != "--skip-build" ]]; then
  echo "[stratos] 正在构建满血 fat-LTO release..."
  (cd "$STRATOS_DIR" && "${BUILD_CMD[@]}")
else
  for bin in stratos stratos-ui; do
    if [[ ! -x "$TARGET_DIR/$bin" ]]; then
      echo "[stratos] 找不到预构建产物：$TARGET_DIR/$bin（请去掉 --skip-build）" >&2
      exit 1
    fi
  done
fi

mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"
install -m 755 "$TARGET_DIR/stratos" "$BIN_DIR/stratos"
install -m 755 "$TARGET_DIR/stratos-ui" "$BIN_DIR/stratos-ui"

# 导出与窗口图标完全一致的 256x256 PNG 应用图标
"$BIN_DIR/stratos-ui" --export-icon "$ICON_DIR/stratos.png"

# 仅在有效 dev-build-hub 检出目录下记录 hub 路径（独立安装无需本地检出）
if [[ -f "$HUB_ROOT/tools/onboard.sh" && -f "$HUB_ROOT/.github/workflows/reusable-build.yml" ]]; then
  "$BIN_DIR/stratos" config set-hub "$HUB_ROOT" >/dev/null
fi

cat >"$APP_DIR/stratos.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=STRATOS
GenericName=Cloud Forge & Telemetry Deck
Comment=Pure-Rust control deck for dev-build-hub (MC Mod / Rust / C++)
Exec=${BIN_DIR}/stratos-ui
Icon=${ICON_DIR}/stratos.png
Terminal=false
Categories=Development;Utility;
Keywords=rust;ci;github;r2;build;minecraft;stratos;
StartupWMClass=stratos
EOF

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi

echo "[stratos] 已安装："
echo "  CLI : $BIN_DIR/stratos"
echo "  GUI : $BIN_DIR/stratos-ui"
echo "  桌面 : $APP_DIR/stratos.desktop"
if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
  echo "  提示 : 请将 $BIN_DIR 加入 PATH（例如 export PATH=\"$BIN_DIR:\$PATH\"）"
fi
