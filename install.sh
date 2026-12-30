#!/usr/bin/env bash
# Instalador de AidyCExplorer para cualquier Linux (no requiere AidyCOS).
#
#   curl -fsSL https://raw.githubusercontent.com/aidycsolutions-ctrl/aidycexplorer/main/install.sh | bash
#
# o desde la carpeta descomprimida de aidycexplorer-<versión>.tar.gz:  ./install.sh
#
# Opciones:
#   --user        instala solo para tu usuario en ~/.local (por defecto, sin sudo)
#   --system      instala para todos en /opt/aidyc/aidycexplorer + /usr/local/bin (pide sudo)
#   --default     además, usa AidyCExplorer para abrir carpetas (solo tu usuario)
#   --no-deps     no intenta instalar GTK ni GStreamer (ni lo necesario para compilar)
#   --ref REF     rama o tag a descargar cuando no hay copia local (por defecto: main)
set -euo pipefail

REPO="aidycsolutions-ctrl/aidycexplorer"
REF="main"
SYSTEM=0
DEPS=1
MAKE_DEFAULT=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --system) SYSTEM=1 ;;
    --user) SYSTEM=0 ;;
    --default) MAKE_DEFAULT=1 ;;
    --no-deps) DEPS=0 ;;
    --ref) REF="${2:?falta valor para --ref}"; shift ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "Opción desconocida: $1" >&2; exit 2 ;;
  esac
  shift
done

say() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }

# --- Fuente: carpeta local o descarga del repo ----------------------------
SRC=""
if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
  SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi
if [[ -z "$SRC" || ! ( -f "$SRC/Cargo.toml" || -f "$SRC/aidycexplorer" ) ]]; then
  command -v curl >/dev/null 2>&1 || { echo "Falta curl para descargar AidyCExplorer." >&2; exit 1; }
  TMP="$(mktemp -d)"
  trap 'rm -rf "$TMP"' EXIT
  say "Descargando AidyCExplorer ($REF)…"
  curl -fsSL "https://github.com/${REPO}/archive/${REF}.tar.gz" | tar -xz -C "$TMP"
  SRC="$(find "$TMP" -mindepth 1 -maxdepth 1 -type d | head -n1)"
  [[ -f "$SRC/Cargo.toml" ]] || { echo "La descarga no contiene AidyCExplorer." >&2; exit 1; }
fi

SUDO=""
if [[ "$(id -u)" != 0 ]]; then
  SUDO="sudo"
fi

# El .tar.gz trae el programa ya compilado; desde el código fuente hay que compilarlo.
BUILD=1
[[ -f "$SRC/aidycexplorer" ]] && BUILD=0

# --- Dependencias ----------------------------------------------------------
install_deps() {
  local build=()
  if command -v apt-get >/dev/null 2>&1; then
    say "Instalando dependencias (apt)…"
    $SUDO apt-get update -qq || true
    [[ "$BUILD" == 1 ]] && build=(build-essential pkg-config libgtk-4-dev libgstreamer1.0-dev)
    $SUDO apt-get install -y libgtk-4-1 libgstreamer1.0-0 gstreamer1.0-plugins-base \
      gstreamer1.0-plugins-good "${build[@]}" || true
    # Aparte: si la distribución no tiene uno de estos, no debe impedir lo demás.
    $SUDO apt-get install -y gstreamer1.0-gtk4 || true
    $SUDO apt-get install -y libarchive-tools bzip2 xz-utils || true
    $SUDO apt-get install -y 7zip || $SUDO apt-get install -y p7zip-full || true
    $SUDO apt-get install -y gvfs udisks2 || true
  elif command -v dnf >/dev/null 2>&1; then
    say "Instalando dependencias (dnf)…"
    [[ "$BUILD" == 1 ]] && build=(gcc pkgconf-pkg-config gtk4-devel gstreamer1-devel)
    $SUDO dnf install -y gtk4 gstreamer1-plugins-base gstreamer1-plugins-good "${build[@]}" || true
    $SUDO dnf install -y gstreamer1-plugin-gtk4 || true
    $SUDO dnf install -y bsdtar bzip2 xz || true
    $SUDO dnf install -y 7zip || $SUDO dnf install -y p7zip-plugins || true
    $SUDO dnf install -y gvfs udisks2 || true
  elif command -v pacman >/dev/null 2>&1; then
    say "Instalando dependencias (pacman)…"
    [[ "$BUILD" == 1 ]] && build=(base-devel)
    $SUDO pacman -S --needed --noconfirm gtk4 gst-plugins-base gst-plugins-good gst-plugin-gtk4 "${build[@]}" || true
    $SUDO pacman -S --needed --noconfirm libarchive bzip2 xz || true
    $SUDO pacman -S --needed --noconfirm 7zip || true
    $SUDO pacman -S --needed --noconfirm gvfs udisks2 || true
  elif command -v zypper >/dev/null 2>&1; then
    say "Instalando dependencias (zypper)…"
    [[ "$BUILD" == 1 ]] && build=(gcc pkgconf-pkg-config gtk4-devel gstreamer-devel)
    $SUDO zypper --non-interactive install libgtk-4-1 gstreamer-plugins-base \
      gstreamer-plugins-good "${build[@]}" || true
    $SUDO zypper --non-interactive install gstreamer-plugin-gtk4 || true
    $SUDO zypper --non-interactive install bsdtar bzip2 xz || true
    $SUDO zypper --non-interactive install 7zip || true
    $SUDO zypper --non-interactive install gvfs udisks2 || true
  else
    warn "Gestor de paquetes no reconocido. Instala a mano GTK 4 y GStreamer (bsdtar y 7zip para extraer comprimidos; gvfs y udisks2 para los discos)."
  fi
}

if [[ "$DEPS" == 1 ]]; then
  install_deps
fi

if [[ "$BUILD" == 1 ]]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "Falta Rust 1.92 o superior para compilar AidyCExplorer. Instálalo desde https://rustup.rs" >&2
    echo "o usa un paquete ya compilado: https://github.com/${REPO}/releases" >&2
    exit 1
  fi
  say "Compilando AidyCExplorer (unos minutos la primera vez)…"
  cargo build --release --locked --manifest-path "$SRC/Cargo.toml" --target-dir "$SRC/target"
  BINARY="$SRC/target/release/aidycexplorer"
else
  BINARY="$SRC/aidycexplorer"
fi
"$BINARY" --version >/dev/null || {
  echo "El programa no arranca aquí: faltan GTK 4.12 o GStreamer, o se compiló en un sistema más nuevo." >&2
  exit 1
}

# --- Instalación -------------------------------------------------------------
if [[ "$SYSTEM" == 1 ]]; then
  APP_DIR="/opt/aidyc/aidycexplorer"
  BIN_DIR="/usr/local/bin"
  SHARE="/usr/share"
  RUN="$SUDO"
else
  APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/aidycexplorer"
  BIN_DIR="$HOME/.local/bin"
  SHARE="${XDG_DATA_HOME:-$HOME/.local/share}"
  RUN=""
fi

say "Instalando en $APP_DIR"
$RUN rm -rf "${APP_DIR:?}/aidycexplorer" # la versión 1.x, en Python
$RUN install -d -m 0755 "$APP_DIR" "$BIN_DIR" "$SHARE/applications" "$SHARE/pixmaps"
$RUN install -m 0755 "$BINARY" "$BIN_DIR/aidycexplorer"
$RUN install -m 0644 "$SRC/aidycexplorer.png" "$SHARE/pixmaps/aidycexplorer.png"
$RUN install -m 0644 "$SRC/README.md" "$APP_DIR/README.md"
$RUN install -m 0755 "$SRC/uninstall.sh" "$APP_DIR/uninstall.sh"

# Exec con ruta completa: el menú lo encuentra aunque ~/.local/bin no esté en el PATH.
TMP_DESKTOP="$(mktemp)"
sed -e "s|^Exec=aidycexplorer|Exec=${BIN_DIR}/aidycexplorer|" -e "s|^TryExec=aidycexplorer|TryExec=${BIN_DIR}/aidycexplorer|" \
  "$SRC/aidycexplorer.desktop" >"$TMP_DESKTOP"
$RUN install -m 0644 "$TMP_DESKTOP" "$SHARE/applications/aidycexplorer.desktop"
rm -f "$TMP_DESKTOP"

for size in 16 24 32 48 64 128 256 512; do
  if [[ -f "$SRC/icons/aidycexplorer-${size}.png" ]]; then
    $RUN install -D -m 0644 "$SRC/icons/aidycexplorer-${size}.png" \
      "$SHARE/icons/hicolor/${size}x${size}/apps/aidycexplorer.png"
  fi
done
$RUN gtk-update-icon-cache -f "$SHARE/icons/hicolor" >/dev/null 2>&1 || true
$RUN update-desktop-database "$SHARE/applications" >/dev/null 2>&1 || true

if [[ "$MAKE_DEFAULT" == 1 ]]; then
  say "AidyCExplorer abrirá las carpetas de tu usuario"
  "$BINARY" --set-default
fi

say "AidyCExplorer instalado."
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) warn "$BIN_DIR no está en tu PATH; el menú de aplicaciones sí lo encuentra." ;;
esac
echo
echo "  Ábrelo desde el menú de aplicaciones, o ejecuta:  aidycexplorer"
if [[ "$SYSTEM" == 1 ]]; then
  echo "  Para desinstalar:                                 $APP_DIR/uninstall.sh --system"
else
  echo "  Para desinstalar:                                 $APP_DIR/uninstall.sh"
fi
