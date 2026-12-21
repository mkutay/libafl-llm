#!/bin/bash
# Run libafl-llm jobs on one rented Vast.ai GPU instance, from libafl-llm/:
#   cloud/vast.sh up                rent the cheapest matching offer, start it, and copy and build this working tree there
#   cloud/vast.sh sync              copy and build this working tree there again
#   cloud/vast.sh run NAME COMMAND  start job NAME, which runs COMMAND in /opt/libafl-llm there, then wait for it
#   cloud/vast.sh wait NAME         wait for job NAME to end, then copy back runs/NAME*
#   cloud/vast.sh push PATH...      copy local paths under libafl-llm/ to the same place there
#   cloud/vast.sh pull PATH...      copy paths under libafl-llm/ back from there
#   cloud/vast.sh ssh [COMMAND]     open a shell there, or run one command
#   cloud/vast.sh status            show the instance
#   cloud/vast.sh down              destroy the instance; its data goes with it
# COMMAND runs in a login shell and writes its outputs under runs/NAME. A job also
# keeps its output in runs/NAME.log, its exit status in runs/NAME.exit, the host in
# runs/NAME.host.txt, and the code's commit and uncommitted changes in runs/NAME.source.
# Settings: VAST_IMAGE (default: the tools image of this cloud/Dockerfile), VAST_QUERY,
# VAST_DISK (GB), VAST_KEY (SSH private key, whose public half is registered with
# `vastai create ssh-key`) and VAST_LOGIN ('-u USER -p TOKEN ghcr.io' for a private image).
set -euo pipefail
cd "$(dirname "$0")/.."
STATE=runs/.vast
TOOLS=ghcr.io/mkutay/libafl-llm-tools
QUERY=${VAST_QUERY:-gpu_name=RTX_4090 num_gpus=1 verified=true rentable=true direct_port_count>=1 reliability>0.98 cuda_vers>=12.4 cpu_cores_effective>=16 cpu_ram>=32 disk_space>=50 inet_down>=500 geolocation notin [CN]}
DISK=${VAST_DISK:-50}
KEY=${VAST_KEY:-$HOME/.ssh/id_ed25519}
REMOTE=/opt/libafl-llm

py() {
  local code=$1
  shift
  python3 -I -c "$code" "$@"
}
instance() {
  cat "$STATE/id" 2> /dev/null || { echo "no instance: run cloud/vast.sh up" >&2; exit 1; }
}

# The image that the workflow builds from this cloud/Dockerfile.
image() {
  echo "${VAST_IMAGE:-$TOOLS:$(py 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest()[:16])' cloud/Dockerfile)}"
}

# published IMAGE: whether ghcr.io serves IMAGE without a login.
published() {
  local name=${1#ghcr.io/} token
  token=$(curl -fsS "https://ghcr.io/token?scope=repository:${name%:*}:pull" 2> /dev/null \
    | py 'import json, sys; print(json.load(sys.stdin)["token"])' 2> /dev/null) || return 1
  curl -fsSI -o /dev/null -H "Authorization: Bearer $token" \
    -H 'Accept: application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json' \
    "https://ghcr.io/v2/${name%:*}/manifests/${name##*:}" 2> /dev/null
}

# The CLI exits 0 even when the API refuses a request, so these read what it prints.
# field NAME: one field of the instance, empty if the API gives none.
field() {
  vastai show instance "$(instance)" --raw 2> /dev/null | py '
import json, sys
try:
    d = json.load(sys.stdin)
except ValueError:
    d = {}
d = d if isinstance(d, dict) and "id" in d else {}
print(d.get(sys.argv[1]) or "")' "$1"
}

# listed ID: "yes" or "no" if the account has the instance, empty if the API does not answer.
listed() {
  vastai show instances --raw 2> /dev/null | py '
import json, sys
try:
    ids = {str(d["id"]) for d in json.load(sys.stdin)}
except (ValueError, KeyError, TypeError):
    sys.exit()
print("yes" if sys.argv[1] in ids else "no")' "$1"
}

# The instance's SSH host and port, cached once known. A direct connection maps
# port 22 to a public port; otherwise Vast's proxy forwards ssh_port.
address() {
  if [ ! -s "$STATE/address" ]; then
    local found
    found=$(vastai show instance "$(instance)" --raw 2> /dev/null | py '
import json, sys
try:
    d = json.load(sys.stdin)
except ValueError:
    sys.exit()
d = d if isinstance(d, dict) else {}
mapped = (d.get("ports") or {}).get("22/tcp")
if mapped and d.get("public_ipaddr"):
    print(d["public_ipaddr"].strip(), mapped[0]["HostPort"])
elif d.get("ssh_host") and d.get("ssh_port"):
    print(d["ssh_host"], d["ssh_port"])')
    [ -n "$found" ] || { echo "instance $(instance) has no SSH address yet" >&2; return 1; }
    echo "$found" > "$STATE/address"
  fi
  cat "$STATE/address"
}

# The ssh command line for the instance, without the remote command.
rsh() {
  local host port
  read -r host port <<< "$(address)"
  [ -n "$port" ] || return 1
  echo "ssh -i $KEY -p $port -o UserKnownHostsFile=$STATE/known_hosts -o StrictHostKeyChecking=accept-new -o ServerAliveInterval=30 -o ConnectTimeout=20 root@$host"
}

# Run one shell command there, in /opt/libafl-llm, in a login shell.
remote() {
  local ssh
  ssh=$(rsh) || return 1
  $ssh "cd $REMOTE && bash -lc $(printf '%q' "$1")"
}

copy() { # copy DIRECTION PATH: rsync PATH, relative to libafl-llm/, "up" or "down"
  local ssh target
  ssh=$(rsh) || return 1
  target=$(dirname "$2")
  if [ "$1" = up ]; then
    remote "mkdir -p $(printf '%q' "$target")"
    rsync -az -e "${ssh% *}" "$2" "${ssh##* }:$REMOTE/$target/"
  else
    mkdir -p "$target"
    rsync -az -e "${ssh% *}" "${ssh##* }:$REMOTE/$2" "$target/"
  fi
}

# Copy this working tree there: the files that git tracks or does not ignore, and
# SOURCE, which names the commit and lists uncommitted changes. runs/ and target/
# there are kept.
send() {
  local tree=$STATE/tree ssh
  rm -rf "$tree"
  mkdir -p "$tree"
  git ls-files -z -co --exclude-standard \
    | rsync -a --from0 --files-from=- --ignore-missing-args ./ "$tree/"
  { echo "commit $(git rev-parse HEAD)"; git status --short; git diff HEAD; } > "$tree/SOURCE"
  ssh=$(rsh) || return 1
  rsync -az --delete --exclude=/runs/ --exclude=/target/ -e "${ssh% *}" "$tree/" "${ssh##* }:$REMOTE/"
}

# Build the copied tree there, with the build's output in runs/build.log there.
build() {
  echo "instance $(instance): building $(remote 'head -n 1 SOURCE')" >&2
  if ! remote 'mkdir -p runs && cargo build --release --locked > runs/build.log 2>&1'; then
    remote 'tail -n 30 runs/build.log' >&2 || true
    echo "the build failed; fix it and run cloud/vast.sh sync, or cloud/vast.sh down" >&2
    exit 1
  fi
}

up() {
  if [ -f "$STATE/id" ]; then
    echo "instance $(cat "$STATE/id") exists; run cloud/vast.sh down first" >&2
    exit 1
  fi
  local image offer id status
  image=$(image)
  if [[ $image == ghcr.io/* && -z ${VAST_LOGIN:-} ]] && ! published "$image"; then
    echo "$image is not public: wait for the tools image workflow, make its package public, or set VAST_LOGIN" >&2
    exit 1
  fi
  mkdir -p "$STATE"
  offer=$(vastai search offers "$QUERY" -o dph --raw | py '
import json, sys
offers = json.load(sys.stdin)
if offers:
    o = offers[0]
    print("offer %s: %s, $%.3f/h, %s, %s with %s cores, reliability %.3f"
          % (o["id"], o.get("gpu_name"), o.get("dph_total", 0), o.get("geolocation"),
             o.get("cpu_name"), o.get("cpu_cores_effective"), o.get("reliability", 0)), file=sys.stderr)
    print(o["id"])')
  [ -n "$offer" ] || { echo "no offer matches: $QUERY" >&2; exit 1; }
  id=$(vastai create instance "$offer" --image "$image" --disk "$DISK" --ssh --direct \
    --label libafl-llm ${VAST_LOGIN:+--login "$VAST_LOGIN"} --raw | py '
import json, sys
try:
    print(json.load(sys.stdin).get("new_contract") or "")
except ValueError:
    pass')
  [ -n "$id" ] || { echo "could not rent offer $offer" >&2; exit 1; }
  echo "$id" > "$STATE/id"
  # Billing has started: destroy the instance if this stops before it is ready.
  trap 'echo "start-up did not finish; destroying instance $id" >&2; down' EXIT
  echo "instance $id: waiting until it runs" >&2
  for _ in $(seq 180); do
    status=$(field actual_status)
    case "$status" in
      running) break ;;
      exited | unknown | offline) echo "instance $id is $status: $(field status_msg)" >&2; exit 1 ;;
    esac
    sleep 10
  done
  [ "$status" = running ]
  for _ in $(seq 30); do
    remote true 2> /dev/null && break
    sleep 10
  done
  send
  remote "mkdir -p runs; setsid nohup bash -l cloud/start.sh $(printf '%q' "$image") > runs/start.log 2>&1 < /dev/null &"
  echo "instance $id: serving Ollama and pulling the model" >&2
  for _ in $(seq 120); do
    remote 'test -f runs/start.done' 2> /dev/null && break
    if remote 'test -f runs/start.failed' 2> /dev/null; then
      remote 'cat runs/start.failed' >&2
      exit 1
    fi
    sleep 10
  done
  remote 'test -f runs/start.done'
  trap - EXIT
  remote 'cat runs/host.txt'
  build
}

run() {
  local name=${1:?usage: cloud/vast.sh run NAME COMMAND}
  shift
  [ $# -gt 0 ] || { echo "usage: cloud/vast.sh run NAME COMMAND" >&2; exit 2; }
  if remote "test -e runs/$name.log"; then
    echo "job $name exists there; choose another NAME" >&2
    exit 1
  fi
  mkdir -p runs
  printf '%s\n' "cd $REMOTE" "$*" > "runs/$name.sh"
  copy up "runs/$name.sh"
  remote "cp SOURCE runs/$name.source && cp runs/host.txt runs/$name.host.txt
setsid nohup bash -c 'bash -l runs/$name.sh > runs/$name.log 2>&1; echo \$? > runs/$name.exit' > /dev/null 2>&1 < /dev/null &"
  echo "$name: started on instance $(instance); if this stops, resume with cloud/vast.sh wait $name" >&2
  wait_job "$name"
}

wait_job() {
  local name=$1
  until remote "test -f runs/$name.exit" 2> /dev/null; do
    sleep 60
    remote "tail -n 1 runs/$name.log" 2> /dev/null | cut -c1-160 >&2 || true
  done
  for path in "runs/$name.log" "runs/$name.exit" "runs/$name.host.txt" "runs/$name.source"; do copy down "$path"; done
  if remote "test -e runs/$name"; then copy down "runs/$name"; fi
  echo "$name: exit $(cat "runs/$name.exit"), copied to runs/" >&2
  return "$(cat "runs/$name.exit")"
}

down() {
  local id
  id=$(instance)
  vastai destroy instance "$id" -y
  for _ in $(seq 30); do
    if [ "$(listed "$id")" = no ]; then
      rm -rf "$STATE"
      echo "instance $id destroyed" >&2
      return 0
    fi
    sleep 2
  done
  echo "instance $id may still exist and bill: check https://cloud.vast.ai/instances/ and run cloud/vast.sh down again" >&2
  exit 1
}

# Job names become file names there and here. Functions that rely on set -e are
# called on their own, since bash ignores set -e in a function called from && or if.
job() {
  [[ ${1:-} =~ ^[A-Za-z0-9._-]+$ ]] || { echo "NAME may use only letters, digits, '.', '_' and '-'" >&2; exit 2; }
}

command=${1:-}
shift || true
case "$command" in
  up) up ;;
  sync)
    send
    build
    ;;
  run)
    job "${1:-}"
    run "$@"
    ;;
  wait)
    job "${1:-}"
    wait_job "$1"
    ;;
  push) for path in "$@"; do copy up "$path"; done ;;
  pull) for path in "$@"; do copy down "$path"; done ;;
  ssh)
    if [ $# -gt 0 ]; then
      remote "$*"
    else
      ssh=$(rsh)
      ${ssh/ssh /ssh -t } "cd $REMOTE; exec bash -l"
    fi
    ;;
  status) vastai show instance "$(instance)" ;;
  down) down ;;
  *) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
