#!/usr/bin/env bash
# Reproducible notarizable macOS Mach-O release pipeline for croft (#3103):
#   1. Fast PGO instrumentation build (`-Cprofile-generate`, temporal PGO)
#   2. Representative CLI + TUI training pass + `llvm-profdata merge`
#      (via `scripts/macos_pgo_train.py`, with automatic host-arch fallback
#      when cross-building `x86_64-apple-darwin` on Apple Silicon without Rosetta)
#   3. PGO + PGSO + MergeFunctions (+ AArch64 Machine Outliner on arm64)
#      release build linked with rustc's bundled `ld64.lld` (`--icf=all`,
#      `-dead_strip`, `-no_exported_symbols`, string deduplication/tail-merge,
#      and IRPGO Balanced Partitioning startup + compression ordering)
#   4. `strip`, Hardened Runtime signing (`codesign --options runtime`), and
#      strict Mach-O / signature / ObjC-framework / CLI verification
#
# Preserves `panic = "unwind"`, zero unsigned executable pages, and native
# Apple notarization / Hardened Runtime compatibility.
#
# Usage:
#   scripts/build_release_macos.sh [--target <triple>] [--output <path>] [--print-flags]
#   scripts/build_release_macos.sh [output_binary]
#
# Environment overrides:
#   TARGET                    Rust macOS target triple (default: host triple)
#   WORK_DIR                  Scratch dir for PGO artifacts (default: /tmp/croft-release-macos-$TARGET)
#   JOBS                      Cargo parallelism cap (default: 2)
#   MACOSX_DEPLOYMENT_TARGET  Minimum macOS version (default: 11.0 arm64 / 10.12 x86_64)
#   PGO_PROFDATA              Optional pre-merged .profdata (skips stages 1-2)
#   PGO_GEN_TARGET            Optional target triple used for PGO training
#   LLD_PATH                  Override bundled ld64.lld (`none` forces Apple ld64)
#   LLVM_PROFDATA             Override llvm-profdata executable path
#   CODESIGN_IDENTITY         Signing identity (default: `-` ad-hoc; non-`-` adds `--timestamp`)
#   SKIP_VERIFY               Set to `1` to skip final verification pass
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
      sed -n '2,31p' "${BASH_SOURCE[0]}"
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
TARGET="${TARGET_ARG:-${TARGET:-$HOST_TRIPLE}}"

case "$TARGET" in
  aarch64-apple-darwin)
    DEFAULT_DEPLOY="11.0"
    ;;
  x86_64-apple-darwin)
    DEFAULT_DEPLOY="10.12"
    ;;
  *)
    echo "error: unsupported macOS target triple: '$TARGET' (expected aarch64-apple-darwin or x86_64-apple-darwin)" >&2
    exit 1
    ;;
esac

MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-$DEFAULT_DEPLOY}"
export MACOSX_DEPLOYMENT_TARGET

OUT_BIN="${OUT_ARG:-$REPO_ROOT/target/$TARGET/release/croft}"
WORK_DIR="${WORK_DIR:-/tmp/croft-release-macos-$TARGET}"
JOBS="${JOBS:-2}"
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:--}"
PGO_GEN_TARGET="${PGO_GEN_TARGET:-$TARGET}"

SYSROOT="${RUSTC_SYSROOT_OVERRIDE:-$(rustc --print sysroot 2>/dev/null || true)}"

resolve_lld() {
  if [ "${LLD_PATH:-}" = "none" ]; then
    return 0
  fi
  if [ -n "${LLD_PATH:-}" ] && [ -x "$LLD_PATH" ]; then
    printf '%s\n' "$LLD_PATH"
    return 0
  fi
  if [ -n "$SYSROOT" ] && [ -n "$HOST_TRIPLE" ]; then
    local bundled="$SYSROOT/lib/rustlib/$HOST_TRIPLE/bin/gcc-ld/ld64.lld"
    if [ -x "$bundled" ]; then
      printf '%s\n' "$bundled"
      return 0
    fi
  fi
  return 0
}

LLD="$(resolve_lld)"
PROFDATA_PATH="${PGO_PROFDATA:-$WORK_DIR/merged.profdata}"

build_pgo_gen_flags() {
  printf '%s' \
    "-Cprofile-generate=$WORK_DIR/prof-raw -Cllvm-args=-pgo-temporal-instrumentation"
}

build_pgo_use_flags() {
  local profdata="$1"
  local cross_profile="$2"
  local flags=""
  flags="-Cprofile-use=$profdata"
  flags="$flags -Cllvm-args=-pgso=true"
  flags="$flags -Cllvm-args=-pgso-cutoff-instr-prof=990000"
  flags="$flags -Cllvm-args=-hot-callsite-threshold=400"
  flags="$flags -Cllvm-args=-locally-hot-callsite-threshold=225"
  flags="$flags -Cllvm-args=-inline-threshold=100"
  flags="$flags -Cllvm-args=-inlinehint-threshold=175"
  flags="$flags -Cllvm-args=-enable-merge-functions=true"

  if [ "$TARGET" = "aarch64-apple-darwin" ]; then
    # `croft` compiles at `opt-level = 3` (not `z`) so hot functions stay fast;
    # enabling LLVM's AArch64MachineOutliner outlines repeated arm64 sequences
    # across the main crate (-2.7 MiB __text, zero startup/scroll regression).
    flags="$flags -Cllvm-args=-enable-machine-outliner=always"
  fi

  if [ "$cross_profile" = "1" ]; then
    flags="$flags -Cllvm-args=-no-pgo-warn-mismatch"
  fi

  if [ -n "$LLD" ]; then
    # Deliberately omit `-dead_strip_dylibs`: `src/clipboard.rs` (`NSPasteboard`)
    # and `trash` (`NSFileManager`) resolve Objective-C classes dynamically via
    # `objc_getClass` without direct C symbol references to AppKit/Foundation.
    flags="$flags -Clink-arg=--ld-path=$LLD"
    flags="$flags -Clink-arg=-Wl,--icf=all"
    flags="$flags -Clink-arg=-Wl,-dead_strip"
    flags="$flags -Clink-arg=-Wl,-no_exported_symbols"
    flags="$flags -Clink-arg=-Wl,--deduplicate-strings"
    flags="$flags -Clink-arg=-Wl,--tail-merge-strings"
    flags="$flags -Clink-arg=-Wl,--irpgo-profile=$profdata"
    flags="$flags -Clink-arg=-Wl,--bp-startup-sort=function"
    flags="$flags -Clink-arg=-Wl,--bp-compression-sort=both"
    flags="$flags -Clink-arg=-Wl,--bp-compression-sort-startup-functions"
    if [ "$TARGET" = "aarch64-apple-darwin" ]; then
      flags="$flags -Clink-arg=-Wl,-fixup_chains"
    fi
    if [ "$cross_profile" = "1" ]; then
      flags="$flags -Clink-arg=-Wl,--no-pgo-warn-mismatch"
    fi
  else
    flags="$flags -Clink-arg=-Wl,-dead_strip"
    flags="$flags -Clink-arg=-Wl,-exported_symbol,_main"
    if [ "$TARGET" = "aarch64-apple-darwin" ]; then
      flags="$flags -Clink-arg=-Wl,-fixup_chains"
    fi
  fi

  printf '%s' "$flags"
}

build_codesign_args() {
  local args="--force --options runtime"
  if [ "$CODESIGN_IDENTITY" != "-" ]; then
    args="$args --timestamp"
  fi
  args="$args --sign $CODESIGN_IDENTITY"
  printf '%s' "$args"
}

if [ "$PRINT_FLAGS" -eq 1 ]; then
  CROSS_FLAG=0
  if [ "$PGO_GEN_TARGET" != "$TARGET" ]; then
    CROSS_FLAG=1
  fi
  echo "TARGET=$TARGET"
  echo "HOST_TRIPLE=$HOST_TRIPLE"
  echo "MACOSX_DEPLOYMENT_TARGET=$MACOSX_DEPLOYMENT_TARGET"
  echo "OUT_BIN=$OUT_BIN"
  echo "LINKER=${LLD:-ld64}"
  echo "PGO_GEN_RUSTFLAGS=$(build_pgo_gen_flags)"
  echo "PGO_USE_RUSTFLAGS=$(build_pgo_use_flags "$PROFDATA_PATH" "$CROSS_FLAG")"
  echo "CODESIGN_ARGS=$(build_codesign_args)"
  exit 0
fi

for tool in cargo rustc python3 strip codesign otool file; do
  command -v "$tool" >/dev/null 2>&1 \
    || { echo "error: required tool not found: $tool" >&2; exit 1; }
done

mkdir -p "$WORK_DIR"

CROSS_PROFILE=0
if [ -n "${PGO_PROFDATA:-}" ]; then
  [ -f "$PGO_PROFDATA" ] || { echo "error: PGO_PROFDATA not found: $PGO_PROFDATA" >&2; exit 1; }
  echo "==> [1-2/4] Reusing provided PGO profile: $PROFDATA_PATH"
  if [ "$PGO_GEN_TARGET" != "$TARGET" ]; then
    CROSS_PROFILE=1
  fi
else
  GEN_TARGET="$PGO_GEN_TARGET"
  can_run_target=1
  if [ "$GEN_TARGET" != "$HOST_TRIPLE" ]; then
    # Probe whether this Apple Silicon host has Rosetta 2 for x86_64 execution.
    if [ "$GEN_TARGET" = "x86_64-apple-darwin" ] && [ "$HOST_TRIPLE" = "aarch64-apple-darwin" ]; then
      if ! arch -x86_64 /usr/bin/true >/dev/null 2>&1; then
        can_run_target=0
      fi
    else
      can_run_target=0
    fi
  fi

  if [ "$can_run_target" -eq 0 ]; then
    echo "==> [1/4] Target $GEN_TARGET cannot execute on host $HOST_TRIPLE; training with host-arch IRPGO ($HOST_TRIPLE)"
    GEN_TARGET="$HOST_TRIPLE"
    CROSS_PROFILE=1
    if [ "$GEN_TARGET" = "aarch64-apple-darwin" ]; then
      GEN_DEPLOY="11.0"
    else
      GEN_DEPLOY="$MACOSX_DEPLOYMENT_TARGET"
    fi
  else
    GEN_DEPLOY="$MACOSX_DEPLOYMENT_TARGET"
  fi

  echo "==> [1/4] Building PGO-instrumented binary ($GEN_TARGET, jobs=$JOBS)..."
  rm -rf "$WORK_DIR/prof-raw"
  mkdir -p "$WORK_DIR/prof-raw"
  MACOSX_DEPLOYMENT_TARGET="$GEN_DEPLOY" \
  CARGO_PROFILE_RELEASE_LTO=false \
  CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  CARGO_PROFILE_RELEASE_STRIP=false \
  RUSTFLAGS="$(build_pgo_gen_flags)" \
    cargo build --release --locked --bin croft --target "$GEN_TARGET" \
    --target-dir "$WORK_DIR/target-pgo-gen" -j "$JOBS"
  GEN_BIN="$WORK_DIR/target-pgo-gen/$GEN_TARGET/release/croft"

  echo "==> [2/4] Collecting CLI + TUI PGO profiles and merging profdata..."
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

echo "==> [3/4] Building PGO + PGSO Mach-O release binary ($TARGET, linker=${LLD:-ld64}, jobs=$JOBS)..."
PGO_USE_FLAGS="$(build_pgo_use_flags "$PROFDATA_PATH" "$CROSS_PROFILE")"
MACOSX_DEPLOYMENT_TARGET="$MACOSX_DEPLOYMENT_TARGET" \
RUSTFLAGS="$PGO_USE_FLAGS" \
  cargo build --release --locked --bin croft --target "$TARGET" \
  --target-dir "$WORK_DIR/target-pgo-use" -j "$JOBS"

BUILT_BIN="$WORK_DIR/target-pgo-use/$TARGET/release/croft"
mkdir -p "$(dirname "$OUT_BIN")"
cp "$BUILT_BIN" "$OUT_BIN"
chmod 755 "$OUT_BIN"

echo "==> [4/4] Stripping, Hardened Runtime signing, and verifying Mach-O output..."
strip "$OUT_BIN"
if [ "$CODESIGN_IDENTITY" != "-" ]; then
  codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$OUT_BIN"
else
  codesign --force --options runtime --sign - "$OUT_BIN"
fi

if [ "${SKIP_VERIFY:-0}" != "1" ]; then
  VERIFY_ARGS=(
    verify "$OUT_BIN"
    --target "$TARGET"
    --require-hardened-runtime
    --require-framework AppKit
    --require-framework Foundation
    --max-export-trie 4096
  )
  if [ "$TARGET" = "$HOST_TRIPLE" ] || { [ "$TARGET" = "x86_64-apple-darwin" ] && [ "$HOST_TRIPLE" = "aarch64-apple-darwin" ] && arch -x86_64 /usr/bin/true >/dev/null 2>&1; }; then
    VERIFY_ARGS+=(--run-smoke)
  fi
  python3 "$REPO_ROOT/scripts/macos_pgo_train.py" "${VERIFY_ARGS[@]}"
fi

echo "Done: $OUT_BIN"
