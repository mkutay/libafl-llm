# The tools that libafl-llm runs with on a Linux x86_64 GPU host: the official
# Lean kernel with coverage, Nanoda, con-leche, the LLVM tools that read the
# kernel's profiles, Ollama and Rust. libafl-llm itself is not in the image:
# `scripts/vast.py` copies a working tree to the instance and builds it there.
# The workflow `.github/workflows/tools.yml` builds the image once per version
# of this file and tags it with the file's hash. The model is pulled when an
# instance starts.

FROM ubuntu:24.04 AS base
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git zstd python3 rsync procps build-essential \
      clang-18 libclang-rt-18-dev llvm-18 cmake make pkgconf \
      libgmp-dev libuv1-dev libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# The official kernel, instrumented as in the README (the fork's kernel-coverage
# branch), with one build job per CPU but at most one per 2 GB of memory. Only
# what running Lean needs is kept: no build tree, C sources or language-server
# indexes.
FROM base AS lean
ARG LEAN_COMMIT=ecf6e526fbab154bce752432c3d71a80f757bacf
WORKDIR /src
RUN git init -q lean4 \
    && git -C lean4 fetch -q --depth 1 https://github.com/mkutay/lean4 ${LEAN_COMMIT} \
    && git -C lean4 checkout -q FETCH_HEAD \
    && jobs=$(awk '/MemTotal/ {print int($2 / 2097152)}' /proc/meminfo) \
    && jobs=$(( jobs < $(nproc) ? jobs : $(nproc) )) && jobs=$(( jobs > 0 ? jobs : 1 )) \
    && cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON \
      -DCMAKE_C_COMPILER=clang-18 -DCMAKE_CXX_COMPILER=clang++-18 \
    && cmake --build lean4/build/release --parallel "$jobs" \
    && mkdir -p /opt/lean/lib \
    && cp -a lean4/build/release/stage1/bin /opt/lean/ \
    && cp -a lean4/build/release/stage1/lib/lean /opt/lean/lib/ \
    && find /opt/lean/lib -type f \( -name '*.c' -o -name '*.ilean' \) -delete \
    && rm -rf /src/lean4 \
    && /opt/lean/bin/lean --version | grep -q "${LEAN_COMMIT}"

# con-leche from the Lean 4.36.0 release.
FROM base AS conleche
RUN curl -fsSL https://github.com/leanprover/lean4/releases/download/v4.36.0/lean-4.36.0-linux.tar.zst \
      | tar --zstd -x -C /tmp lean-4.36.0-linux/bin/con-leche \
    && mkdir -p /opt/con-leche/bin \
    && mv /tmp/lean-4.36.0-linux/bin/con-leche /opt/con-leche/bin/ \
    && rm -rf /tmp/lean-4.36.0-linux \
    && /opt/con-leche/bin/con-leche --help | grep -q '^usage: con-leche'

# Ollama, at the version that served the recorded runs.
FROM base AS ollama
ARG OLLAMA_VERSION=0.40.16
RUN mkdir -p /opt/ollama \
    && curl -fsSL https://github.com/ollama/ollama/releases/download/v${OLLAMA_VERSION}/ollama-linux-amd64.tar.zst \
      | tar --zstd -x -C /opt/ollama

FROM base
ARG RUST_VERSION=1.98.1
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:/opt/ollama/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs \
      | sh -s -- -y --profile minimal --default-toolchain ${RUST_VERSION} --no-modify-path
RUN cargo install --locked --git https://github.com/ammkrn/nanoda_lib \
      --rev 7aa17cf6d5aca6a298db935f5a317076db2d1e25 \
      --root /opt/nanoda --bin nanoda_bin nanoda_lib \
    && rm -rf /opt/cargo/registry /opt/cargo/git
COPY --from=lean /opt/lean /opt/lean
COPY --from=conleche /opt/con-leche /opt/con-leche
COPY --from=ollama /opt/ollama /opt/ollama
# Ollama serves one request at a time, since batching requests together changes
# replies, and keeps the model loaded.
ENV LIBAFL_LLM_LEAN=/opt/lean/bin/lean \
    LIBAFL_LLM_NANODA=/opt/nanoda/bin/nanoda_bin \
    LIBAFL_LLM_CON_LECHE=/opt/con-leche/bin/con-leche \
    LIBAFL_LLM_LLVM=/usr/lib/llvm-18/bin \
    OLLAMA_HOST=127.0.0.1:11434 OLLAMA_NUM_PARALLEL=1 OLLAMA_KEEP_ALIVE=-1
# Vast's SSH sessions do not get the image's environment, so login shells read it from here.
RUN { env | grep -E '^(RUSTUP_HOME|CARGO_HOME|LIBAFL_LLM_[A-Z_]+|OLLAMA_[A-Z_]+)=' | sed 's/^/export /' \
      && echo 'export PATH="/opt/cargo/bin:/opt/ollama/bin:$PATH"'; } > /etc/profile.d/libafl-llm.sh
WORKDIR /opt/libafl-llm
