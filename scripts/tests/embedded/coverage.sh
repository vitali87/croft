#!/usr/bin/env bash
# Run from the repository root on x86_64 Linux. Keep every instrumented
# binary and raw measurement out of Cargo's build and the uploaded reports.
set -euo pipefail
suite=scripts/tests/embedded
out=target/embedded-coverage
mkdir -p "$out"
scratch=$(mktemp -d target/embedded-XXXXXX)
trap 'rm -rf "$scratch"' EXIT

export COVERAGE_RCFILE="$PWD/$suite/coverage.ini"
export COVERAGE_FILE="$PWD/$scratch/.coverage"
python3 -m coverage run "$suite/test_embedded.py"
python3 -m coverage combine "$scratch"
python3 -m coverage report
python3 -m coverage xml -o "$out/python.xml"

node --experimental-test-coverage --test-coverage-include='crates/**' --test-coverage-include='src/app/web_preview/**' \
    --test-reporter=spec --test-reporter-destination=stdout \
    --test-reporter=lcov --test-reporter-destination="$out/web.lcov" \
    --test scripts/tests/web_term_test.js "$suite/browser_test.cjs" "$suite"/preview_*.cjs

pager=crates/croft-software-ts-pack/src
python3 "$suite/pager_vectors.py" "$scratch"
gcc -O0 --coverage -fprofile-update=atomic -pthread -I"$pager" \
    "$suite/cold_pager_test.c" -lzstd -o "$scratch/pager-test"
(cd "$scratch" && timeout 30s ./pager-test)
python3 -m gcovr --root . --filter "$pager/cold_pager.c" --print-summary \
    --sonarqube-metric line --sonarqube "$out/pager.xml" "$scratch"
grep -q 'cold_pager.c' "$out/pager.xml"
