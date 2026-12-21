# shellcheck shell=sh
# The image's settings for login shells, which is how Vast's SSH sessions and
# `cloud/vast.sh` jobs run: tool paths and a fixed Ollama configuration.
export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo
export PATH="/opt/cargo/bin:/opt/ollama/bin:$PATH"
export LIBAFL_LLM_LEAN=/opt/lean/bin/lean
export LIBAFL_LLM_NANODA=/opt/nanoda/bin/nanoda_bin
export LIBAFL_LLM_CON_LECHE=/opt/con-leche/bin/con-leche
export LIBAFL_LLM_LLVM=/usr/lib/llvm-18/bin
# One request at a time, since batching requests together changes replies; keep the model loaded.
export OLLAMA_HOST=127.0.0.1:11434 OLLAMA_NUM_PARALLEL=1 OLLAMA_KEEP_ALIVE=-1
