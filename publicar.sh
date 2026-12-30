#!/usr/bin/env bash
# Publica AidyCExplorer en GitHub: sube main y crea la release de la versión
# actual con el .deb y el .tar.gz.
#
#   ./publicar.sh                # pruebas, push de main y release de la versión actual
#   ./publicar.sh --sin-release  # solo pruebas y push
#
# Para una versión nueva, sube version en Cargo.toml y haz
# commit antes. El .deb y el .tar.gz solo sirven en sistemas con una glibc igual o
# más nueva que la de este equipo (ver build-dist.sh). AidyCOS instala el .tar.gz de
# la última release: con --sin-release, sus equipos no reciben los cambios.
set -euo pipefail

REPO="aidycsolutions-ctrl/aidycexplorer"
ROOT="$(cd "$(dirname "$0")" && pwd)"
RELEASE=1

for arg in "$@"; do
  case "$arg" in
    --sin-release) RELEASE=0 ;;
    -h|--help) sed -n '2,11p' "$0"; exit 0 ;;
    *) echo "Opción desconocida: $arg" >&2; exit 2 ;;
  esac
done

cd "$ROOT"
if [[ -n "$(git status --porcelain)" ]]; then
  echo "Hay cambios sin commit. Haz commit primero (lo que se publica es lo commiteado)." >&2
  exit 1
fi
if [[ "$(git rev-parse --abbrev-ref HEAD)" != main ]]; then
  echo "Publica desde la rama main." >&2
  exit 1
fi

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)"
[[ -n "$VERSION" ]] || { echo "No encontré la versión en Cargo.toml." >&2; exit 1; }

echo "==> Pruebas…"
cargo test --locked --quiet

echo "==> Subiendo main a github.com/$REPO (AidyCExplorer $VERSION)…"
git push origin main

if [[ "$RELEASE" != 1 ]]; then
  echo "Código publicado (sin release)."
  exit 0
fi

if gh release view "v${VERSION}" --repo "$REPO" >/dev/null 2>&1; then
  echo "La release v${VERSION} ya existe: código subido, release sin cambios."
  echo "Para una release nueva, sube version en Cargo.toml."
  exit 0
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
git archive HEAD | tar -x -C "$WORK"
bash "$WORK/build-dist.sh" >/dev/null
DEB="$(ls "$WORK"/dist/*.deb)"
TARBALL="$(ls "$WORK"/dist/*.tar.gz)"

NOTES="$(git log -1 --format=%B HEAD | sed '/^Co-Authored-By:/d')

**Instalar o actualizar (cualquier Linux; compila el programa, necesita Rust 1.92 o superior):**
\`\`\`bash
curl -fsSL https://raw.githubusercontent.com/${REPO}/main/install.sh | bash
\`\`\`
**Debian / Ubuntu:** descarga \`$(basename "$DEB")\` y ejecuta \`sudo apt install ./$(basename "$DEB")\`.
**Otro Linux sin internet en el equipo:** descarga \`$(basename "$TARBALL")\`, descomprímelo y ejecuta \`./install.sh\`."

echo "==> Creando release v${VERSION}…"
gh release create "v${VERSION}" --repo "$REPO" --target main \
  --title "AidyCExplorer ${VERSION}" --notes "$NOTES" \
  "$DEB" \
  "$TARBALL"
