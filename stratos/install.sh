#!/usr/bin/env bash
# install.sh —— 编译并安装 STRATOS（纯 Rust CLI `stratos` + 原生桌面控制台 `stratos-ui` + 桌面启动器）
set -euo pipefail

STRATOS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HUB_ROOT="$(cd "$STRATOS_DIR/.." && pwd)"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/256x256/apps"

BUILD_CMD=()
if command -v devbox >/dev/null 2>&1; then
  BUILD_CMD=(devbox release --workspace)
  TARGET_DIR="$(cd "$STRATOS_DIR" && devbox path)/release"
else
  BUILD_CMD=(cargo build --release --workspace)
  TARGET_DIR="$STRATOS_DIR/target/release"
fi

if [[ "${1:-}" != "--skip-build" ]]; then
  echo "[stratos] 正在构建满血 fat-LTO release..."
  (cd "$STRATOS_DIR" && "${BUILD_CMD[@]}")
fi

mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"
install -m 755 "$TARGET_DIR/stratos" "$BIN_DIR/stratos"
install -m 755 "$TARGET_DIR/stratos-ui" "$BIN_DIR/stratos-ui"

# 导出与窗口图标完全一致的 256x256 PNG 应用图标
"$BIN_DIR/stratos-ui" --export-icon "$ICON_DIR/stratos.png"

# 记录当前 hub 路径到用户本地 XDG 配置（源码零硬编码个人路径）
"$BIN_DIR/stratos" config set-hub "$HUB_ROOT" >/dev/null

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

echo "[stratos] 已安装："
echo "  CLI : $BIN_DIR/stratos"
echo "  GUI : $BIN_DIR/stratos-ui"
echo "  桌面 : $APP_DIR/stratos.desktop"
