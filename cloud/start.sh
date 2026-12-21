#!/bin/bash
# Instance start-up, which `cloud/vast.sh up` runs in a login shell as
# `cloud/start.sh IMAGE`: serve Ollama, pull the model and check its digest, and
# describe the host. Writes runs/start.done, or runs/start.failed with the reason.
set -uo pipefail
IMAGE=${1:-unknown}
MODEL=${LIBAFL_LLM_MODEL:-gemma4:12b-it-q4_K_M}
DIGEST=${LIBAFL_LLM_MODEL_DIGEST:-6114515d63c17436a7c0417d82820ac65ad643e2806c5a3c89cb62846436ed0b}
cd /opt/libafl-llm && mkdir -p runs && rm -f runs/start.done runs/start.failed || exit 1
fail() { echo "$*" > runs/start.failed; exit 1; }
# Interactive SSH sessions open a plain shell, not Vast's tmux.
touch /root/.no_auto_tmux

serving() { curl -fsS http://127.0.0.1:11434/api/version > /dev/null 2>&1; }
if ! serving; then
  nohup ollama serve > runs/ollama.log 2>&1 &
  echo $! > runs/ollama.pid
fi
for _ in $(seq 120); do
  serving && break
  sleep 1
done
serving || fail "ollama serve did not start; see runs/ollama.log"
ollama pull "$MODEL" > runs/ollama-pull.log 2>&1 || fail "ollama pull $MODEL failed"
got=$(curl -fsS http://127.0.0.1:11434/api/tags | python3 -I -c '
import json, sys
name = sys.argv[1]
print(next((m["digest"] for m in json.load(sys.stdin)["models"] if name in (m["name"], m["model"])), ""))' "$MODEL")
[ "$got" = "$DIGEST" ] || fail "model digest $got, expected $DIGEST"

{
  echo "image: $IMAGE"
  echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //'), $(nproc) threads, quota $(cat /sys/fs/cgroup/cpu.max 2> /dev/null || echo unknown)"
  echo "memory: $(free -g | awk '/^Mem:/ {print $2}') GiB"
  nvidia-smi --query-gpu=name,driver_version,memory.total --format=csv,noheader 2>&1 | sed 's/^/gpu: /'
  echo "lean: $("$LIBAFL_LLM_LEAN" --version)"
  echo "rust: $(rustc --version)"
  echo "ollama: $(ollama --version 2>&1 | tail -n 1), $(env | grep -E '^OLLAMA_' | sort | tr '\n' ' ')"
  echo "model: $MODEL $got"
} > runs/host.txt || fail "could not write runs/host.txt"
touch runs/start.done || fail "could not mark start-up complete"
