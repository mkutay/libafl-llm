# The libafl-llm stack for a Linux x86_64 GPU host: the official Lean kernel
# with coverage, Nanoda, con-leche, the LLVM tools that read the kernel's
# profiles, Ollama and libafl-llm. `cloud/image.sh` builds it from the
# committed HEAD and pushes it. The model is not in the image: `cloud/start.sh`
# pulls it and checks its digest.

ARG UBUNTU=ubuntu:24.04

FROM ${UBUNTU} AS base
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git zstd python3 rsync procps build-essential \
      clang-18 libclang-rt-18-dev llvm-18 cmake make pkgconf \
      libgmp-dev libuv1-dev libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# The official kernel, instrumented as in the README (the fork's kernel-coverage branch).
FROM base AS lean
ARG LEAN_COMMIT=ecf6e526fbab154bce752432c3d71a80f757bacf
WORKDIR /src
RUN git init lean4 && cd lean4 \
    && git remote add origin https://github.com/mkutay/lean4 \
    && git fetch --depth 1 origin ${LEAN_COMMIT} && git checkout FETCH_HEAD
# One job per CPU, but at most one per 2 GB of memory.
RUN jobs=$(awk '/MemTotal/ {print int($2 / 2097152)}' /proc/meminfo) \
    && jobs=$(( jobs < $(nproc) ? jobs : $(nproc) )) && jobs=$(( jobs > 0 ? jobs : 1 )) \
    && cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON \
      -DCMAKE_C_COMPILER=clang-18 -DCMAKE_CXX_COMPILER=clang++-18 \
    && cmake --build lean4/build/release --parallel "$jobs"
# Only what running Lean needs: no C sources, language-server indexes or object files.
RUN mkdir -p /opt/lean/lib \
    && cp -a lean4/build/release/stage1/bin /opt/lean/ \
    && cp -a lean4/build/release/stage1/lib/lean /opt/lean/lib/ \
    && find /opt/lean/lib -type f \( -name '*.c' -o -name '*.ilean' \) -delete \
    && /opt/lean/bin/lean --version | grep -q "${LEAN_COMMIT}"

# con-leche from the Lean 4.36.0 release.
FROM base AS conleche
RUN curl -fsSL -o /tmp/lean.tar.zst \
      https://github.com/leanprover/lean4/releases/download/v4.36.0/lean-4.36.0-linux.tar.zst \
    && mkdir -p /opt/con-leche/bin \
    && tar --zstd -xf /tmp/lean.tar.zst -C /tmp lean-4.36.0-linux/bin/con-leche \
    && mv /tmp/lean-4.36.0-linux/bin/con-leche /opt/con-leche/bin/ \
    && rm -rf /tmp/lean.tar.zst /tmp/lean-4.36.0-linux \
    && (ldd /opt/con-leche/bin/con-leche || true)

# Ollama, at the version that served the recorded runs.
FROM base AS ollama
ARG OLLAMA_VERSION=0.40.16
RUN mkdir -p /opt/ollama \
    && curl -fsSL https://github.com/ollama/ollama/releases/download/v${OLLAMA_VERSION}/ollama-linux-amd64.tar.zst \
      | tar --zstd -x -C /opt/ollama

FROM base
ARG RUST_VERSION=1.98.1
ARG COMMIT=unknown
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
WORKDIR /opt/libafl-llm
COPY . .
# target/lib.json lets run-folder drivers link against the library, as `build.py` scripts do.
RUN cargo build --release --locked \
    && cargo build --release --locked --lib --message-format=json > target/lib.json \
    && echo "${COMMIT}" > COMMIT \
    && ln -s /opt/libafl-llm/cloud/profile.sh /etc/profile.d/libafl-llm.sh
# Tool paths are in cloud/profile.sh, which login shells read.
CMD ["bash", "/opt/libafl-llm/cloud/start.sh"]
