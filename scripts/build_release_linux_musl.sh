#!/usr/bin/env bash
# Reproducible Linux musl PGO + PGSO release pipeline for croft:
#   1. Fast host-arch PGO instrumentation build (`-Cprofile-generate`)
#   2. Representative CLI + TUI training pass + `llvm-profdata merge`
#      (via `scripts/macos_pgo_train.py train`)
#   3. PGO + PGSO + MergeFunctions static musl release build via `cargo zigbuild`
#
# Uses LLVM IR-level PGO (`-Cllvm-args=-no-pgo-warn-mismatch`) trained on the
# native `x86_64-unknown-linux-gnu` host so static musl builds gain full PGO
# branch/inline/PGSO optimization without depending on musl `libprofiler_builtins`.
#
# Usage:
#   scripts/build_release_linux_musl.sh [--target <triple>] [--output <path>] [--print-flags]
#   scripts/build_release_linux_musl.sh [output_binary]
#
# Environment overrides:
#   TARGET              Rust Linux musl target triple (default: x86_64-unknown-linux-musl)
#   WORK_DIR            Scratch dir for PGO artifacts (default: /tmp/croft-release-linux-$TARGET)
#   JOBS                Cargo parallelism cap (default: nproc or 2)
#   PGO_PROFDATA        Optional pre-merged .profdata (skips stages 1-2)
#   LLVM_PROFDATA       Override llvm-profdata executable path
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

TARGET_ARG=""
OUT_ARG=""
PRINT_FLAGS=0

while [ $# -gt 0 ]; do
  case "$1" in
    --target)
      [ $# -ge 2 ] || { echo "error: --target requires a value" >&2; exit 2; }
      TARGET_ARG="$2"
      shift 2
      ;;
    --output|-o)
      [ $# -ge 2 ] || { echo "error: $1 requires a value" >&2; exit 2; }
      OUT_ARG="$2"
      shift 2
      ;;
    --print-flags)
      PRINT_FLAGS=1
      shift
      ;;
    -h|--help)
      sed -n '2,20p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    -*)
      echo "error: unknown flag: $1" >&2
      exit 2
      ;;
    *)
      if [ -z "$OUT_ARG" ]; then
        OUT_ARG="$1"
        shift
      else
        echo "error: unexpected argument: $1" >&2
        exit 2
      fi
      ;;
  esac
done

detect_host_triple() {
  if [ -n "${HOST_TRIPLE_OVERRIDE:-}" ]; then
    printf '%s\n' "$HOST_TRIPLE_OVERRIDE"
    return
  fi
  rustc -vV 2>/dev/null | sed -n 's/^host: //p' | head -n 1
}

HOST_TRIPLE="$(detect_host_triple)"
TARGET="${TARGET_ARG:-${TARGET:-x86_64-unknown-linux-musl}}"

case "$TARGET" in
  x86_64-unknown-linux-musl|aarch64-unknown-linux-musl)
    ;;
  *)
    echo "error: unsupported Linux musl target triple: '$TARGET' (expected x86_64-unknown-linux-musl or aarch64-unknown-linux-musl)" >&2
    exit 1
    ;;
esac

OUT_BIN="${OUT_ARG:-$REPO_ROOT/target/$TARGET/release/croft}"
WORK_DIR_EXPLICIT="${WORK_DIR:-}"
WORK_DIR="${WORK_DIR_EXPLICIT:-${TMPDIR:-/tmp}/croft-release-linux-$TARGET.XXXXXX}"
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 2)}"
PROFDATA_PATH="${PGO_PROFDATA:-$WORK_DIR/merged.profdata}"

build_pgo_gen_flags() {
  printf '%s' "-Cprofile-generate=$WORK_DIR/prof-raw"
}

build_pgo_use_flags() {
  local profdata="$1"
  printf '%s' "\
-Cprofile-use=$profdata \
-Cllvm-args=-no-pgo-warn-mismatch \
-Cllvm-args=-pgso=true \
-Cllvm-args=-pgso-cutoff-instr-prof=990000 \
-Cllvm-args=-hot-callsite-threshold=400 \
-Cllvm-args=-locally-hot-callsite-threshold=225 \
-Cllvm-args=-inline-threshold=100 \
-Cllvm-args=-inlinehint-threshold=175 \
-Cllvm-args=-enable-merge-functions=true"
}

if [ "$PRINT_FLAGS" -eq 1 ]; then
  echo "TARGET=$TARGET"
  echo "HOST_TRIPLE=$HOST_TRIPLE"
  echo "OUT_BIN=$OUT_BIN"
  echo "PGO_GEN_RUSTFLAGS=$(build_pgo_gen_flags)"
  echo "PGO_USE_RUSTFLAGS=$(build_pgo_use_flags "$PROFDATA_PATH")"
  exit 0
fi

for tool in cargo rustc python3; do
  command -v "$tool" >/dev/null 2>&1 \
    || { echo "error: required tool not found: $tool" >&2; exit 1; }
done

if [ -z "$WORK_DIR_EXPLICIT" ]; then
  WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/croft-release-linux-${TARGET}.XXXXXX")"
  chmod 700 "$WORK_DIR"
  trap 'rm -rf "$WORK_DIR"' EXIT
  PROFDATA_PATH="${PGO_PROFDATA:-$WORK_DIR/merged.profdata}"
else
  mkdir -p "$WORK_DIR"
fi

if [ -n "${PGO_PROFDATA:-}" ]; then
  [ -f "$PGO_PROFDATA" ] || { echo "error: PGO_PROFDATA not found: $PGO_PROFDATA" >&2; exit 1; }
  echo "==> [1-2/3] Reusing provided PGO profile: $PROFDATA_PATH"
else
  echo "==> [1/3] Building PGO-instrumented host binary ($HOST_TRIPLE, jobs=$JOBS)..."
  rm -rf "$WORK_DIR/prof-raw"
  mkdir -p "$WORK_DIR/prof-raw"
  CARGO_PROFILE_RELEASE_LTO=false \
  CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  CARGO_PROFILE_RELEASE_STRIP=false \
  RUSTFLAGS="$(build_pgo_gen_flags)" \
    cargo build --release --locked --bin croft --target "$HOST_TRIPLE" \
    --target-dir "$WORK_DIR/target-pgo-gen" -j "$JOBS"
  GEN_BIN="$WORK_DIR/target-pgo-gen/$HOST_TRIPLE/release/croft"

  echo "==> [2/3] Collecting CLI + TUI PGO profiles and merging profdata..."
  TRAIN_ARGS=(
    --binary "$GEN_BIN"
    --repo-root "$REPO_ROOT"
    --work-dir "$WORK_DIR"
    --output "$PROFDATA_PATH"
  )
  if [ -n "${LLVM_PROFDATA:-}" ]; then
    TRAIN_ARGS+=(--llvm-profdata "$LLVM_PROFDATA")
  fi
  python3 "$REPO_ROOT/scripts/macos_pgo_train.py" train "${TRAIN_ARGS[@]}"
fi

echo "==> [3/3] Building PGO + PGSO Linux musl release binary ($TARGET, jobs=$JOBS)..."
RUSTFLAGS="$(build_pgo_use_flags "$PROFDATA_PATH")" \
  cargo zigbuild --profile release --locked --bin croft --target "$TARGET" \
  --target-dir "$WORK_DIR/target-pgo-use" -j "$JOBS"

BUILT_BIN="$WORK_DIR/target-pgo-use/$TARGET/release/croft"
mkdir -p "$(dirname "$OUT_BIN")"
cp "$BUILT_BIN" "$OUT_BIN"
chmod 755 "$OUT_BIN"

echo "Done: $OUT_BIN"
