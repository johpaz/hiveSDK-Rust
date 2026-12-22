#!/usr/bin/env bash
# Lanza una versión de los paquetes npm y Python del SDK: pones el número y el script deja TODO con ese número, crea el
# tag y lo empuja (lo que dispara .github/workflows/release.yml: construye las seis plataformas, publica en npm y PyPI y
# crea el release de GitHub con los binarios del gateway).
#
# Uso:  scripts/release.sh X.Y.Z [opciones]
#   -n         ensayo: muestra qué cambiaría y deja todo como estaba (no commitea, no crea tag, no empuja)
#   -y         no pide confirmación antes de commitear y empujar
#   -m "texto" mensaje del commit (por defecto: "release vX.Y.Z")
#   --no-push  commitea y crea el tag en local, pero no empuja
#
# Los crates de Rust (hive-agent-core y hive-gateway-rust) llevan su propia versión y se publican a mano con
# scripts/publish-crates.sh: este script NO los toca (solo los lee para mostrarlos en el README).
#
# Con la versión X.Y.Z esto actualiza:
#   packages/npm/package.json               (version y los seis paquetes por plataforma de optionalDependencies)
#   packages/python/pyproject.toml          (version)
#   README.md                               (la línea entre <!-- release:start --> y <!-- release:end -->)
#   CHANGELOG.md                            («## Sin publicar» pasa a «## npm y Python X.Y.Z (fecha)»; esa sección es el texto
#                                            del release de GitHub)
# y después: commit de SOLO esos archivos, tag anotado vX.Y.Z y push de la rama y del tag.
set -euo pipefail
cd "$(dirname "$0")/.."

v=""; yes=0; dry=0; push=1; msg=""
while [ $# -gt 0 ]; do
  case "$1" in
    -y) yes=1 ;;
    -n) dry=1 ;;
    --no-push) push=0 ;;
    -m) shift; msg="${1:?falta el mensaje tras -m}" ;;
    -*) echo "opción desconocida: $1" >&2; exit 1 ;;
    *)  v="${1#v}" ;;
  esac
  shift
done
semver='^[0-9]+\.[0-9]+\.[0-9]+$'
[[ "$v" =~ $semver ]] || { echo "uso: scripts/release.sh X.Y.Z [-n] [-y] [-m mensaje] [--no-push]" >&2; exit 1; }
tag="v$v"
branch="$(git rev-parse --abbrev-ref HEAD)"
msg="${msg:-release $tag}"
today="$(date +%Y-%m-%d)"

NPM=packages/npm/package.json; PY=packages/python/pyproject.toml
files=("$NPM" "$PY" README.md CHANGELOG.md)
npm_now="$(python3 -c "import json;print(json.load(open('$NPM'))['version'])")"
py_now="$(sed -n 's/^version = "\(.*\)"/\1/p' "$PY" | head -1)"
[ "$npm_now" = "$py_now" ] || { echo "npm ($npm_now) y Python ($py_now) ya están desalineados: arréglalo a mano antes de lanzar" >&2; exit 1; }
current="$npm_now"

git rev-parse -q --verify "refs/tags/$tag" >/dev/null && { echo "el tag $tag ya existe en local" >&2; exit 1; }
git ls-remote --exit-code --tags origin "$tag" >/dev/null 2>&1 && { echo "el tag $tag ya existe en origin" >&2; exit 1; }
[ "$v" != "$current" ] || { echo "los paquetes ya están en $v: elige una versión nueva" >&2; exit 1; }
[ "$(printf '%s\n' "$current" "$v" | sort -V | tail -1)" = "$v" ] \
  || { echo "La versión $v no es mayor que la actual ($current): elige una posterior a $current" >&2; exit 1; }

# Una versión que ya está en los registros no se puede volver a publicar: se comprueba antes de crear nada.
npm_has="$(curl -fsS -m 15 "https://registry.npmjs.org/@johpaz%2Fhive-sdk-rust/$v" -o /dev/null -w '%{http_code}' 2>/dev/null || true)"
[ "$npm_has" != "200" ] || { echo "@johpaz/hive-sdk-rust@$v ya está publicado en npm: elige otra versión" >&2; exit 1; }
pypi_has="$(curl -fsS -m 15 "https://pypi.org/pypi/johpaz-hive-sdk-rust/$v/json" -o /dev/null -w '%{http_code}' 2>/dev/null || true)"
[ "$pypi_has" != "200" ] || { echo "johpaz-hive-sdk-rust $v ya está publicado en PyPI: elige otra versión" >&2; exit 1; }

# Solo se commitean los archivos de arriba: cualquier otro cambio pendiente debe estar ya commiteado (el tag apunta a ese commit
# y el CI construye lo que hay en él, no lo que hay en tu carpeta).
other="$(git status --porcelain | awk '{print $2}' | grep -vxF -f <(printf '%s\n' "${files[@]}") || true)"
if [ -n "$other" ]; then
  echo "Hay cambios sin commitear que NO forman parte del release:" >&2; echo "$other" | sed 's/^/  /' >&2
  echo "Commitéalos antes (el tag publicaría el commit sin ellos)." >&2; exit 1
fi

echo "Rama: $branch · paquetes npm y Python: $current → $v"
crates_core="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
crates_gw="$(python3 -c "import tomllib;print(tomllib.load(open('crates/hive-gateway/Cargo.toml','rb'))['package']['version'])")"

ROOT="$PWD"; backup="$(mktemp -d)"
if [ "$dry" -eq 1 ]; then
  # Ensayo: todo ocurre en una copia temporal; tu carpeta no se toca.
  for f in "${files[@]}"; do mkdir -p "$backup/$(dirname "$f")"; cp "$f" "$backup/$f"; done
  cd "$backup"; trap 'rm -rf "$backup"' EXIT
  restore() { :; }
else
  for f in "${files[@]}"; do mkdir -p "$backup/$(dirname "$f")"; cp "$f" "$backup/$f"; done
  restore() { for f in "${files[@]}"; do cp "$backup/$f" "$ROOT/$f"; done; }
  trap 'rc=$?; [ $rc -eq 0 ] || { restore; echo "Algo falló: se restauraron ${files[*]}." >&2; }' EXIT
  trap 'exit 130' INT TERM
fi

# 1. npm: versión y paquetes por plataforma (todos con la misma).
python3 - "$v" "$NPM" <<'PY'
import re, sys
v, path = sys.argv[1:3]
text = open(path, encoding='utf-8').read()
text, n = re.subn(r'("version"\s*:\s*")[^"]+(")', lambda m: m.group(1) + v + m.group(2), text, count=1)
text, k = re.subn(r'("@johpaz/hive-sdk-rust-[a-z0-9-]+"\s*:\s*")[^"]+(")', lambda m: m.group(1) + v + m.group(2), text)
if n != 1 or k != 6: sys.exit(f'package.json: se esperaba 1 versión y 6 paquetes por plataforma, hay {n} y {k}')
open(path, 'w', encoding='utf-8').write(text)
PY

# 2. Python.
sed -i "0,/^version = \".*\"/s//version = \"$v\"/" "$PY"
grep -q "^version = \"$v\"" "$PY" || { echo "pyproject.toml no quedó en $v" >&2; exit 1; }

# 3. README: la línea de versiones entre marcadores (se crea tras el título si aún no está).
line="**Published:** npm \`@johpaz/hive-sdk-rust\` $v · PyPI \`johpaz-hive-sdk-rust\` $v · crates \`hive-agent-core\` $crates_core and \`hive-gateway-rust\` $crates_gw · [Releases](https://github.com/johpaz/hiveSDK-Rust/releases/tag/$tag)"
python3 - "$line" <<'PY'
import re, sys
line = sys.argv[1]
text = open('README.md', encoding='utf-8').read()
block = f"<!-- release:start -->\n{line}\n<!-- release:end -->"
if '<!-- release:start -->' in text:
    text = re.sub(r'<!-- release:start -->.*?<!-- release:end -->', lambda _: block, text, flags=re.S)
else:
    head, sep, rest = text.partition('\n\n')
    text = f"{head}\n\n{block}\n\n{rest}" if sep else f"{text}\n\n{block}\n"
open('README.md', 'w', encoding='utf-8').write(text)
PY

# 4. CHANGELOG: lo «Sin publicar» pasa a ser esta versión de los paquetes.
python3 - "$v" "$today" <<'PY'
import re, sys
v, today = sys.argv[1:3]
text = open('CHANGELOG.md', encoding='utf-8').read()
m = re.search(r'^## (?:Unreleased|Sin publicar)[ \t]*\n(.*?)(?=^## |\Z)', text, flags=re.S | re.M)
if not m or not m.group(1).strip():
    sys.exit('CHANGELOG.md: no hay nada bajo «## Unreleased». Escribe qué cambia en estos paquetes antes de lanzarlos.')
new = f"## Unreleased\n\n## npm and Python {v} ({today})\n{m.group(1).rstrip()}\n\n"
open('CHANGELOG.md', 'w', encoding='utf-8').write(text[:m.start()] + new + text[m.end():])
PY

echo; echo "Cambios del lanzamiento:"
if [ "$dry" -eq 1 ]; then
  for f in "${files[@]}"; do diff -U0 "$ROOT/$f" "$f" | grep -E '^[+-]' | grep -vE '^(\+\+\+|---)' | sed "s|^|  $f: |" | cut -c1-170 | head -14 || true; done
  echo; echo "Ensayo: tu carpeta no cambió. Sin -n se commitearía, se crearía $tag y se empujaría (publica en npm y PyPI)."; exit 0
fi
git --no-pager diff --stat -- "${files[@]}" | sed 's/^/  /'
if [ "$yes" -ne 1 ]; then
  what="se crea $tag"; [ "$push" -ne 1 ] || what="$what y se empuja (PUBLICA en npm y PyPI: no se puede deshacer)"
  read -r -p "Se commitea lo de arriba, $what. ¿Seguir? [s/N] " ok
  [[ "$ok" =~ ^[sSyY]$ ]] || { restore; echo "Cancelado: nada cambió."; exit 1; }
fi

# 5. Commit (solo los archivos del release), tag anotado y push.
git add -- "${files[@]}"
git commit -m "$msg"
git tag -a "$tag" -m "release $tag"
if [ "$push" -eq 1 ]; then
  git push origin "$branch" "$tag"
  echo "Publicado $tag. Sigue el workflow en la pestaña Actions del repo."
else
  echo "Listo en local. Para publicar: git push origin $branch $tag"
fi
