#!/usr/bin/env sh

set -ex

CARGO=cargo
if [ "${CROSS}" = "1" ]; then
    export CARGO_NET_RETRY=5
    export CARGO_NET_TIMEOUT=10

    cargo install cross --git https://github.com/cross-rs/cross --rev c7dee4d008475ce1c140773cbcd6078f4b86c2aa
    CARGO=cross
fi

# If a test crashes, we want to know which one it was.
export RUST_TEST_THREADS=1
export RUST_BACKTRACE=1

# Honor CARGO_TARGET_DIR (e.g. the Fedora self-test redirects it to local
# disk); the loader search path below must point at the real target dir.
TARGET_ROOT="${CARGO_TARGET_DIR:-${PROJECT_DIR}/target}"

# Doctest binaries run from a temp dir outside target/, so the staged
# open_coroutine_hook dylib is not found via the exe's own directory.
# Put the profile deps dirs on the loader search path. The matching
# profile's deps must come first: debug and release stage the dylib under
# the same filename, and a debug dylib loaded into a release test binary
# deadlocks (reproduced on aarch64-apple-darwin).
run_test() {
    _profile="$1"
    shift
    _other=debug
    [ "$_profile" = debug ] && _other=release
    for d in \
        "${TARGET_ROOT}/${_other}/deps" \
        "${TARGET_ROOT}/${TARGET}/${_other}/deps" \
        "${TARGET_ROOT}/${_profile}/deps" \
        "${TARGET_ROOT}/${TARGET}/${_profile}/deps"; do
        export LD_LIBRARY_PATH="${d}:${LD_LIBRARY_PATH:-}"
        export DYLD_LIBRARY_PATH="${d}:${DYLD_LIBRARY_PATH:-}"
        export PATH="${d}:${PATH}"
    done
    "${CARGO}" test "$@"
}

# test open-coroutine-core mod
cd "${PROJECT_DIR}"/core
run_test debug --target "${TARGET}" --features preemptive,ci
run_test release --target "${TARGET}" --features preemptive,ci --release

# test open-coroutine
cd "${PROJECT_DIR}"/open-coroutine
run_test debug --target "${TARGET}" --features preemptive,ci
run_test release --target "${TARGET}" --features preemptive,ci --release

# test io_uring
if [ "${TARGET}" = "x86_64-unknown-linux-gnu" ]; then
    cd "${PROJECT_DIR}"/core
    run_test debug --target "${TARGET}" --no-default-features --features io_uring,preemptive,ci
    run_test release --target "${TARGET}" --no-default-features --features io_uring,preemptive,ci --release
    cd "${PROJECT_DIR}"/open-coroutine
    run_test debug --target "${TARGET}" --no-default-features --features io_uring,preemptive,ci
    run_test release --target "${TARGET}" --no-default-features --features io_uring,preemptive,ci --release
fi

# test IOCP
if [ "${OS}" = "windows-latest" ]; then
    cd "${PROJECT_DIR}"/core
    run_test debug --target "${TARGET}" --no-default-features --features iocp,preemptive,ci
    run_test release --target "${TARGET}" --no-default-features --features iocp,preemptive,ci --release
    cd "${PROJECT_DIR}"/open-coroutine
    run_test debug --target "${TARGET}" --no-default-features --features iocp,preemptive,ci
    run_test release --target "${TARGET}" --no-default-features --features iocp,preemptive,ci --release
fi
