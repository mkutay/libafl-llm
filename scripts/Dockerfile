# The tools that libafl-llm runs with on a Linux x86_64 GPU host: the Lean nightly
# with the checkers it bundles, the latest Lean release to compare, Clang and LLVM
# for the kernel's coverage, Ollama and Rust. libafl-llm itself is not in the image:
# `scripts/vast.py` copies a working tree to the instance and builds it there,
# with the instrumented kernel. The workflow `.github/workflows/tools.yml` builds
# the image once per version of this file and tags it with the file's hash. The
# model is pulled when an instance starts.

FROM ubuntu:24.04 AS base
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git zstd python3 rsync procps build-essential \
      clang-18 libclang-rt-18-dev llvm-18 libc++-18-dev libc++abi-18-dev \
    && rm -rf /var/lib/apt/lists/*

# The nightly that `lean-toolchain` names, without Lean's own sources and
# language-server indexes, and only the kernel of the latest release.
FROM base AS lean
ARG LEAN_VERSION=4.39.0-nightly-2026-12-25
ARG LEAN_SHA256=59bfc911d390d5e9bb81798b74318740d878dc6fde5651b3b66954cd06a42217
ARG RELEASE_VERSION=4.38.0-rc2
ARG RELEASE_SHA256=b812fbdacc61221f732a61f451e5a67a334e271a634272d4fca2f537a2e4f84a
WORKDIR /tmp
RUN curl -fsSLo lean.tar.zst https://github.com/leanprover/lean4-nightly/releases/download/nightly-${LEAN_VERSION#*nightly-}/lean-${LEAN_VERSION}-linux.tar.zst \
    && echo "${LEAN_SHA256}  lean.tar.zst" | sha256sum -c \
    && mkdir /opt/lean \
    && tar --zstd -xf lean.tar.zst -C /opt/lean --strip-components=1 \
      --exclude='*.ilean' --exclude='lean-*/src' --exclude='lean-*/share' \
    && rm lean.tar.zst \
    && test "$(/opt/lean/bin/lean --short-version)" = "${LEAN_VERSION}"
RUN curl -fsSLo release.tar.zst https://github.com/leanprover/lean4/releases/download/v${RELEASE_VERSION}/lean-${RELEASE_VERSION}-linux.tar.zst \
    && echo "${RELEASE_SHA256}  release.tar.zst" | sha256sum -c \
    && mkdir /opt/lean-release \
    && tar --zstd -xf release.tar.zst -C /opt/lean-release --strip-components=1 \
      --wildcards '*/bin/lean' '*/bin/leanchecker' '*/lib/lean/*.so' \
    && rm release.tar.zst \
    && test "$(/opt/lean-release/bin/lean --short-version)" = "${RELEASE_VERSION}" \
    && /opt/lean-release/bin/leanchecker 2>&1 | grep -q 'usage: leanchecker'

# Ollama, at the version that served the recorded runs.
FROM base AS ollama
ARG OLLAMA_VERSION=0.40.16
RUN mkdir -p /opt/ollama \
    && curl -fsSL https://github.com/ollama/ollama/releases/download/v${OLLAMA_VERSION}/ollama-linux-amd64.tar.zst \
      | tar --zstd -x -C /opt/ollama

FROM base
ARG RUST_VERSION=1.98.1
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:/opt/ollama/bin:/usr/lib/llvm-18/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs \
      | sh -s -- -y --profile minimal --default-toolchain ${RUST_VERSION} --no-modify-path
COPY --from=lean /opt/lean /opt/lean
COPY --from=lean /opt/lean-release /opt/lean-release
COPY --from=ollama /opt/ollama /opt/ollama
# A request's seed fixes its reply only if Ollama serves one request at a time and
# its llama-server saves no contexts to resume from. Saving them also takes most of
# a request's time. Few threads, since they spin while the GPU works.
ENV LIBAFL_LLM_LEAN=/opt/lean LIBAFL_LLM_RELEASE=/opt/lean-release \
    OLLAMA_HOST=127.0.0.1:11434 OLLAMA_NUM_PARALLEL=1 OLLAMA_KEEP_ALIVE=-1 \
    LLAMA_ARG_CTX_CHECKPOINTS=0 LLAMA_ARG_CACHE_RAM=0 LLAMA_ARG_THREADS=4
# Vast's SSH sessions do not get the image's environment, so login shells read it from here.
RUN { env | grep -E '^(RUSTUP_HOME|CARGO_HOME|(LIBAFL_LLM|OLLAMA|LLAMA_ARG)_[A-Z_]+)=' | sed 's/^/export /' \
      && echo 'export PATH="/opt/cargo/bin:/opt/ollama/bin:/usr/lib/llvm-18/bin:$PATH"'; } > /etc/profile.d/libafl-llm.sh
WORKDIR /opt/libafl-llm
