#!/usr/bin/env bash
# Publica en crates.io los crates del SDK desde esta máquina (el CI no publica crates). Por defecto es un ENSAYO:
# `cargo publish --dry-run`, que empaqueta y compila el crate como lo haría crates.io pero no sube nada.
#
# Uso:  scripts/publish-crates.sh [--execute] [-y]
#   --execute  publica de verdad (irreversible: crates.io no permite repetir ni borrar una versión)
#   -y         con --execute, no pide confirmación
#
# Orden: hive-agent-core primero y hive-gateway-rust después, porque el gateway depende del motor. Un crate cuya versión ya
# está en crates.io se omite, así que se puede volver a lanzar el script sin riesgo. Las versiones se cambian a mano en:
#   Cargo.toml                       -> hive-agent-core (versión del workspace)
#   crates/hive-gateway/Cargo.toml   -> hive-gateway-rust
# Requiere haber hecho antes `cargo login` con un token de crates.io.
set -euo pipefail
cd "$(dirname "$0")/.."

execute=0; yes=0
for a in "$@"; do
  case "$a" in
    --execute) execute=1 ;;
    -y) yes=1 ;;
    *) echo "uso: scripts/publish-crates.sh [--execute] [-y]" >&2; exit 1 ;;
  esac
done

CRATES=(hive-agent-core hive-gateway-rust)

# Con --execute el árbol debe estar limpio: lo que se publica es lo que está en el commit, y así queda reproducible.
if [ "$execute" -eq 1 ] && [ -n "$(git status --porcelain)" ]; then
  echo "Hay cambios sin commitear: commitéalos antes de publicar (publicar con --allow-dirty no deja rastro de qué se subió)." >&2
  git status --short | sed 's/^/  /' >&2; exit 1
fi

# Compuertas: las mismas que pide el release (avisos de terceros completos) y el formato.
python3 scripts/third-party-notices.py --check --require-complete >/dev/null || { echo "Los avisos de terceros no están al día (scripts/third-party-notices.py)" >&2; exit 1; }
cargo fmt --all -- --check >/dev/null 2>&1 || { echo "cargo fmt --check falla: ejecuta cargo fmt --all" >&2; exit 1; }

meta="$(cargo metadata --locked --offline --no-deps --format-version 1)"
version_of() { python3 -c "import json,sys;m=json.loads(sys.argv[1]);print(next(p['version'] for p in m['packages'] if p['name']==sys.argv[2]))" "$meta" "$1"; }
published() { # 0 si esa versión ya está en crates.io
  [ "$(curl -s -m 15 -A "hive-publish-check" -o /dev/null -w '%{http_code}' "https://crates.io/api/v1/crates/$1/$2")" = "200" ]
}

echo "Crates a publicar:"; todo=()
for c in "${CRATES[@]}"; do
  v="$(version_of "$c")"
  if published "$c" "$v"; then echo "  $c $v  ya está en crates.io: se omite"
  else echo "  $c $v  PENDIENTE"; todo+=("$c"); fi
done
[ "${#todo[@]}" -gt 0 ] || { echo "Nada que publicar."; exit 0; }

if [ "$execute" -ne 1 ]; then
  echo; echo "Ensayo (sin --execute): cargo publish --dry-run de cada crate pendiente."
  for c in "${todo[@]}"; do
    echo "== $c"; cargo publish -p "$c" --locked --dry-run
  done
  echo; echo "Ensayo terminado: no se subió nada. Para publicar: scripts/publish-crates.sh --execute"
  echo "(Si hive-agent-core sube de versión, el ensayo de hive-gateway-rust falla hasta que el motor esté en crates.io: es normal.)"
  exit 0
fi

if [ "$yes" -ne 1 ]; then
  read -r -p "Se publicarán en crates.io: ${todo[*]}. Es IRREVERSIBLE. ¿Seguir? [s/N] " ok
  [[ "$ok" =~ ^[sSyY]$ ]] || { echo "Cancelado: no se publicó nada."; exit 1; }
fi
for c in "${todo[@]}"; do
  v="$(version_of "$c")"
  echo "== publicando $c $v"
  cargo publish -p "$c" --locked
  # El índice de crates.io tarda unos segundos en ver la versión nueva; el siguiente crate la necesita.
  for _ in $(seq 1 30); do published "$c" "$v" && break; sleep 5; done
done
echo "Publicado: ${todo[*]}"
