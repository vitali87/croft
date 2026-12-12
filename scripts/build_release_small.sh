#!/usr/bin/env bash
# Reproducible Linux x86-64 release pipeline for croft's >=80% binary-size reduction:
#   1. PGO instrumentation build (`-Cprofile-generate`)
#   2. Representative CLI + TUI training pass + `llvm-profdata merge`
#   3. PGO + PGSO release build with `lld --reproduce` tarball capture
#   4. ICF-exact 8-tier section convergence (`scripts/converge_tiers.py`)
#   5. Hybrid 8-region demand-paged ELF packing (`scripts/pack_cold_elf.py`)
#   6. Size and zero-fault CLI verification (`CROFT_PAGER_STATS=1`)
#
# Usage:
#   scripts/build_release_small.sh [output_binary]
#
# Environment overrides:
#   WORK_DIR   Scratch directory for intermediate PGO/relink artifacts
#              (default: private mktemp directory under ${TMPDIR:-/tmp}, removed on exit)
#   JOBS       Cargo parallelism cap (default: min(nproc, 2))
#   ROUNDS     Max convergence rounds for scripts/converge_tiers.py (default: 10)
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_BIN="${1:-$REPO_ROOT/target/release/croft}"
AUTO_WORK_DIR=0
if [ -z "${WORK_DIR:-}" ]; then
  WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/croft-release-small.XXXXXX")"
  AUTO_WORK_DIR=1
else
  mkdir -p "$WORK_DIR"
fi
WORK_DIR="$(cd "$WORK_DIR" && pwd)"
JOBS="${JOBS:-2}"
ROUNDS="${ROUNDS:-10}"

LOCK_DIR=""
STAGING_BIN=""
cleanup() {
  if [ -n "$STAGING_BIN" ] && [ -e "$STAGING_BIN" ]; then
    rm -f "$STAGING_BIN"
  fi
  if [ -n "$LOCK_DIR" ] && [ -d "$LOCK_DIR" ]; then
    rm -rf "$LOCK_DIR"
  fi
  if [ "$AUTO_WORK_DIR" -eq 1 ] && [ -d "$WORK_DIR" ]; then
    rm -rf "$WORK_DIR"
  fi
}
trap cleanup EXIT

if command -v flock >/dev/null 2>&1; then
  exec 9>"$WORK_DIR/.lock"
  if ! flock -n 9; then
    echo "error: another build is already using WORK_DIR=$WORK_DIR" >&2
    exit 1
  fi
else
  LOCK_DIR="$WORK_DIR/.lock.d"
  if ! mkdir "$LOCK_DIR" 2>/dev/null; then
    echo "error: another build is already using WORK_DIR=$WORK_DIR" >&2
    LOCK_DIR=""
    exit 1
  fi
fi

SYSROOT="$(rustc --print sysroot)"
TARGET="x86_64-unknown-linux-gnu"
LLVM_PROFDATA="$SYSROOT/lib/rustlib/$TARGET/bin/llvm-profdata"
LLD="$SYSROOT/lib/rustlib/$TARGET/bin/gcc-ld/ld.lld"

for tool in "$LLVM_PROFDATA" "$LLD" python3 strip strace; do
  command -v "$tool" >/dev/null 2>&1 || [ -x "$tool" ] \
    || { echo "error: required tool not found: $tool" >&2; exit 1; }
done

mkdir -p "$WORK_DIR/prof-raw" "$WORK_DIR/prof-cli" "$WORK_DIR/conv"
rm -rf "$WORK_DIR/prof-raw"/* "$WORK_DIR/prof-cli"/*

echo "==> [1/6] Building PGO-instrumented binary (jobs=$JOBS)..."
RUSTFLAGS="-Cprofile-generate=$WORK_DIR/prof-raw -C target-cpu=x86-64" \
  cargo build --release --locked --bin croft --target "$TARGET" \
  --target-dir "$WORK_DIR/target-pgo-gen" -j "$JOBS"
GEN_BIN="$WORK_DIR/target-pgo-gen/$TARGET/release/croft"

echo "==> [2/6] Collecting CLI + TUI PGO profiles..."
python3 - "$GEN_BIN" "$REPO_ROOT" "$WORK_DIR" <<'PY'
import fcntl, os, pty, select, shutil, struct, subprocess, sys, tempfile, termios, time
sys.path.insert(0, os.path.join(sys.argv[2], "scripts"))
import converge_tiers as ct

gen_bin, repo_root, work_dir = sys.argv[1], sys.argv[2], sys.argv[3]
cli_dir = os.path.join(work_dir, "prof-cli")
tui_dir = os.path.join(work_dir, "prof-raw")

def run_cli(args, stdin_bytes=None):
    env = os.environ.copy()
    env["LLVM_PROFILE_FILE"] = os.path.join(cli_dir, "cli-%p-%m.profraw")
    subprocess.run([gen_bin, *args], input=stdin_bytes, env=env,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)

plot_data = ("\n".join(str(i % 1000) for i in range(100_000)) + "\n").encode()
for argv, sin in [
    (["--version"], None),
    (["--build-info"], None),
    (["--help"], None),
    (["session-host", "--probe"], None),
    (["plot", "--text"], plot_data),
]:
    run_cli(argv, sin)

def run_tui(target, extra_args, keys=None):
    with tempfile.TemporaryDirectory() as td:
        env = os.environ.copy()
        env["LLVM_PROFILE_FILE"] = os.path.join(tui_dir, "tui-%p-%m.profraw")
        env["HOME"] = td
        env["XDG_CONFIG_HOME"] = os.path.join(td, "config")
        env["XDG_CACHE_HOME"] = os.path.join(td, "cache")
        env["XDG_STATE_HOME"] = os.path.join(td, "state")
        env["TERM"] = "xterm-256color"
        m, s = pty.openpty()
        fcntl.ioctl(s, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        p = subprocess.Popen([gen_bin, target, *extra_args], stdin=s, stdout=s, stderr=s,
                             env=env, close_fds=True, preexec_fn=os.setsid)
        os.close(s)
        buf = b""; ans = False; sent = False; t0 = time.monotonic()
        try:
            while time.monotonic() - t0 < 6.0:
                if p.poll() is not None:
                    break
                r, _, _ = select.select([m], [], [], 0.04)
                if r:
                    try: ch = os.read(m, 65536)
                    except OSError: break
                    if not ch: break
                    buf += ch
                    if not ans and b"\x1b[c" in buf:
                        os.write(m, b"\x1b[?62;c"); ans = True
                    if not sent and len(buf) > 512 and time.monotonic() - t0 > 0.35:
                        sent = True
                        for k in (keys or []):
                            os.write(m, k); time.sleep(0.03)
                        time.sleep(0.15)
                        os.write(m, b"\x11")
            if p.poll() is None:
                os.write(m, b"\x11")
                try: p.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    p.terminate(); p.wait(timeout=2.0)
        finally:
            os.close(m)

scroll = [b"\x1b[6~"] * 10 + [b"\x1b[B"] * 10
interactive = scroll + [b"\x06", b"f", b"n", b" ", b"\x1b", b"\x10", b"m", b"o", b"d", b"\x1b", b"x", b"\x1a"]
with tempfile.TemporaryDirectory() as fx_dir:
    fx = ct.make_fixtures(fx_dir, ct.Path(repo_root))
    for target, extra, keys in [
        (fx["empty_ws"], ["--zen"], None),
        (fx["empty_ws"], [], None),
        (fx["large_rs"], ["--zen"], interactive),
        (fx["large_cs"], ["--zen"], scroll),
        (fx["large_cpp"], ["--zen"], scroll),
        (fx["large_md"], ["--zen"], interactive),
        (fx["sqlite"], ["--zen"], None),
        (fx["csv"], ["--zen"], None),
        (fx["svg"], ["--zen"], None),
        (fx["tgz"], ["--zen"], None),
    ]:
        run_tui(target, extra, keys)
PY

"$LLVM_PROFDATA" merge -o "$WORK_DIR/cli.profdata" "$WORK_DIR"/prof-cli/*.profraw
"$LLVM_PROFDATA" merge -o "$WORK_DIR/merged.profdata" "$WORK_DIR"/prof-cli/*.profraw "$WORK_DIR"/prof-raw/*.profraw

echo "==> [3/6] Building PGO + PGSO release binary with linker reproducer..."
REPRO_TAR="$WORK_DIR/croft-repro.tar"
rm -f "$REPRO_TAR"
RUSTFLAGS="\
  -Cprofile-use=$WORK_DIR/merged.profdata \
  -Ctarget-cpu=x86-64 \
  -Cstrip=none \
  -Cllvm-args=-pgso=true \
  -Cllvm-args=-pgso-cutoff-instr-prof=990000 \
  -Cllvm-args=-hot-callsite-threshold=400 \
  -Cllvm-args=-locally-hot-callsite-threshold=225 \
  -Cllvm-args=-inline-threshold=100 \
  -Cllvm-args=-inlinehint-threshold=175 \
  -Clink-arg=-fuse-ld=lld \
  -Clink-arg=-Wl,--gc-sections \
  -Clink-arg=-Wl,-O2 \
  -Clink-arg=-Wl,-z,pack-relative-relocs \
  -Clink-arg=-Wl,--icf=all \
  -Clink-arg=-Wl,-T,$REPO_ROOT/scripts/cold_split.lds \
  -Clink-arg=-Wl,--reproduce=$REPRO_TAR" \
  cargo build --release --locked --bin croft --target "$TARGET" \
  --target-dir "$WORK_DIR/target-pgo-use" -j "$JOBS"

UNSTRIPPED_PGO="$WORK_DIR/target-pgo-use/$TARGET/release/croft"
rm -rf "$WORK_DIR/repro"
mkdir -p "$WORK_DIR/repro"
tar -xf "$REPRO_TAR" -C "$WORK_DIR/repro"
REPRO_DIR="$WORK_DIR/repro/croft-repro"
grep -v '^--reproduce' "$REPRO_DIR/response.txt" > "$REPRO_DIR/relink_base.rsp"

python3 "$REPO_ROOT/scripts/build_hot_order.py" \
  --profdata "$WORK_DIR/cli.profdata" \
  --binary "$UNSTRIPPED_PGO" \
  --output "$WORK_DIR/cli_order.txt"
python3 "$REPO_ROOT/scripts/build_hot_order.py" \
  --profdata "$WORK_DIR/merged.profdata" \
  --binary "$UNSTRIPPED_PGO" \
  --output "$WORK_DIR/tui_order.txt"

echo "==> [4/6] Running ICF-exact 8-tier section convergence..."
python3 "$REPO_ROOT/scripts/converge_tiers.py" \
  --repro-dir "$REPRO_DIR" \
  --cli-order "$WORK_DIR/cli_order.txt" \
  --tui-order "$WORK_DIR/tui_order.txt" \
  --out-prefix "$WORK_DIR/conv/g8" \
  --rounds "$ROUNDS"

echo "==> [5/6] Packing hybrid 8-region demand-paged ELF..."
OUT_DIR="$(dirname "$OUT_BIN")"
mkdir -p "$OUT_DIR"
STAGING_BIN="$(mktemp "$OUT_DIR/.$(basename "$OUT_BIN").tmp.XXXXXX")"
python3 "$REPO_ROOT/scripts/pack_cold_elf.py" \
  --unstripped "$WORK_DIR/conv/g8_unstripped" \
  --stripped "$WORK_DIR/conv/g8_stripped" \
  --output "$STAGING_BIN" \
  --section-tiers \
  --split-ro-tiers \
  --warm-ro-chunk-kb 0 --warm-ro-codec zstd \
  --post-ro-chunk-kb 0 --post-ro-codec zstd \
  --ro-chunk-kb 0 --ro-codec lzma1 \
  --eh-chunk-kb 0 --eh-codec lzma1 \
  --fast-chunk-kb 768 --fast-codec lz4 --fast-bcj e8 \
  --warm-chunk-kb 0 --warm-codec zstd --warm-bcj pie \
  --post-chunk-kb 0 --post-codec zstd --post-bcj pie \
  --chunk-kb 0 --text-codec lzma1 --ice-bcj pie \
  --zstd-level 22 --lz4-level 12 --lzma-preset 6 --dict-kb 0 \
  --prewarm
chmod +x "$STAGING_BIN"

echo "==> [6/6] Verifying packed binary size and zero-fault CLI paths..."
FINAL_SIZE="$(stat -c %s "$STAGING_BIN")"
printf "Final binary: %s (%'d bytes, %.3f MiB)\n" \
  "$OUT_BIN" "$FINAL_SIZE" "$(python3 -c "print($FINAL_SIZE / 1048576.0)")"

for cmd in "--version" "--build-info" "--help" "session-host --probe"; do
  # shellcheck disable=SC2086
  if ! STATS="$(CROFT_PAGER_STATS=1 "$STAGING_BIN" $cmd 2>&1 >/dev/null)"; then
    echo "error: CLI verification command failed: $cmd" >&2
    echo "  output: $STATS" >&2
    exit 1
  fi
  echo "  CLI [$cmd]: $STATS"
  if ! printf '%s\n' "$STATS" | grep -Eq 'faults=0([[:space:]]|$)'; then
    echo "error: missing or non-zero pager faults=0 stats on CLI command: $cmd" >&2
    exit 1
  fi
done

mv -f "$STAGING_BIN" "$OUT_BIN"
STAGING_BIN=""
echo "Done."
