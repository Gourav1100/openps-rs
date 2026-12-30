#!/usr/bin/env bash
# Build Linux/Windows executables in Docker and a macOS DMG natively.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"

usage() {
  echo "Usage: ./build-all.sh [all|linux|windows|macos]"
  echo "Default: all. macOS packaging requires a Mac with Rust and Xcode Command Line Tools."
  echo "On macOS, the Windows build uses the OpenPS profile if the default Colima VM has 2 GiB or less."
  echo "Explicit Docker contexts and hosts take precedence."
  echo "Outputs: artifacts/linux/, artifacts/windows/, artifacts/macos/"
}

target=${1:-all}
if [[ $# -gt 1 ]]; then usage >&2; exit 2; fi
case "$target" in
  -h|--help) usage; exit 0 ;;
  all|linux|windows|macos) ;;
  *) usage >&2; exit 2 ;;
esac

if [[ "$target" == all || "$target" == macos ]]; then
  [[ $(uname -s) == Darwin ]] || {
    echo "macOS DMG creation requires a Mac. Use 'linux' or 'windows' for Docker-only builds." >&2
    exit 1
  }
fi

if [[ "$target" != macos ]]; then
  if docker compose version >/dev/null 2>&1; then
    compose=(docker compose)
  elif command -v docker-compose >/dev/null 2>&1; then
    compose=(docker-compose)
  else
    echo "Docker with Compose is required. Install Docker Desktop or Docker Engine and Compose." >&2
    exit 1
  fi
  docker_available=false
  if docker info >/dev/null 2>&1; then docker_available=true; fi
  use_build_profile=false
  if [[ $(uname -s) == Darwin && -z ${DOCKER_HOST:-} ]] && command -v colima >/dev/null; then
    context=$(docker context show 2>/dev/null || true)
    if [[ $docker_available == false ]]; then
      case "${DOCKER_CONTEXT:-$context}" in
        colima-openps-build) use_build_profile=true ;;
        ""|default|colima) [[ -n ${DOCKER_CONTEXT:-} ]] || use_build_profile=true ;;
      esac
    elif [[ $target != linux && -z ${DOCKER_CONTEXT:-} && $context == colima ]]; then
      memory=$(docker info --format '{{.MemTotal}}')
      if [[ $memory =~ ^[0-9]+$ ]] && (( memory > 0 && memory <= 2147483648 )); then
        use_build_profile=true
      fi
    fi
  fi
  if [[ $use_build_profile == true ]]; then
    echo "Using Colima's openps-build profile for this build."
    profiles=$(colima list --json)
    if grep -Eq '"name"[[:space:]]*:[[:space:]]*"openps-build"' <<< "$profiles"; then
      colima start openps-build --activate=false
    else
      colima start openps-build --activate=false --cpu 4 --memory 8 --disk 40 --mount "$PWD:w"
    fi
    export DOCKER_CONTEXT=colima-openps-build
  fi
  if [[ $docker_available == false || $use_build_profile == true ]] && ! docker info >/dev/null; then
    echo "Docker is unavailable; start your Docker engine and retry." >&2
    exit 1
  fi
fi

if [[ "$target" == all || "$target" == linux ]]; then
  "${compose[@]}" run --build --rm linux-build
fi
if [[ "$target" == all || "$target" == windows ]]; then
  "${compose[@]}" run --build --rm windows-build
fi
if [[ "$target" == all || "$target" == macos ]]; then
  macos_target="$PWD/target/macos-package"
  CARGO_TARGET_DIR="$macos_target" ./scripts/make-dmg.sh
  cargo clean --target-dir "$macos_target"
fi

echo "Build complete. Outputs: $PWD/artifacts/"
