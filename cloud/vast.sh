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
    rows = json.load(sys.stdin)
    if not isinstance(rows, list):
        sys.exit()
    ids = {str(d["id"]) for d in rows}
    if not all(i.isdecimal() for i in ids):
        sys.exit()
except (ValueError, KeyError, TypeError):
    sys.exit()
print("yes" if sys.argv[1] in ids else "no")' "$1"
}

# The instance's SSH host and port, cached once known. A direct connection maps
# port 22 to a public port; otherwise Vast's proxy forwards ssh_port.
address() {
  if [ ! -s "$STATE/address" ]; then
    local found id
    id=$(instance) || return 1
    found=$(vastai show instance "$id" --raw 2> /dev/null | py '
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
    [ -n "$found" ] || { echo "instance $id has no SSH address yet" >&2; return 1; }
    echo "$found" > "$STATE/address"
  fi
  cat "$STATE/address"
}

# Check for a usable key before renting. Agent comments can differ from the file's.
check_key() {
  if ssh-keygen -y -P '' -f "$KEY" > /dev/null 2>&1; then
    return 0
  fi
  if [ ! -f "$KEY.pub" ]; then
    echo "need the public key file $KEY.pub to check the SSH agent" >&2
  elif ssh-add -L 2> /dev/null | awk '
    NR == FNR { type = $1; body = $2; next }
    type && body && $1 == type && $2 == body { found = 1 }
    END { exit !found }' "$KEY.pub" -; then
    return 0
  fi
  local add=ssh-add
  if [[ $OSTYPE == darwin* ]]; then add="ssh-add --apple-use-keychain"; fi
  printf 'cannot use %s without a prompt. Run %s %q or set VAST_KEY to a key without a passphrase.\n' "$KEY" "$add" "$KEY" >&2
  exit 1
}

# Keep ssh arguments separate. rsync -e needs a string and doubles embedded quotes.
rsh() {
  local host port
  read -r host port <<< "$(address)"
  [ -n "$port" ] || return 1
  SSH=(ssh -i "$KEY" -p "$port" -o BatchMode=yes -o IdentitiesOnly=yes
    -o "UserKnownHostsFile=$STATE/known_hosts" -o StrictHostKeyChecking=accept-new -o ServerAliveInterval=30 -o ConnectTimeout=20)
  DEST=root@$host
  printf -v RSH '"%s" ' "${SSH[@]//\"/\"\"}"
}

# Run one shell command there, in /opt/libafl-llm, in a login shell.
remote() {
  rsh || return 1
  "${SSH[@]}" "$DEST" "cd $REMOTE && bash -lc $(printf '%q' "$1")"
}

copy() { # copy DIRECTION PATH: rsync PATH, relative to libafl-llm/, "up" or "down"
  local target
  rsh || return 1
  target=$(dirname "$2")
  if [ "$1" = up ]; then
    remote "mkdir -p -- $(printf '%q' "$target")"
    rsync -az -e "$RSH" -- "$2" "$DEST:$REMOTE/$target/"
  else
    mkdir -p -- "$target"
    rsync -az -e "$RSH" -- "$DEST:$REMOTE/$2" "$target/"
  fi
}

# Copy this working tree there: the files that git tracks or does not ignore, and
# SOURCE, which names the commit and lists uncommitted changes. runs/ and target/
# there are kept.
send() {
  local tree=$STATE/tree
  rsh || return 1
  rm -rf "$tree"
  mkdir -p "$tree"
  git ls-files -z -co --exclude-standard \
    | rsync -a --from0 --files-from=- --ignore-missing-args ./ "$tree/"
  { echo "commit $(git rev-parse HEAD)"; git status --short; git diff HEAD; } > "$tree/SOURCE"
  rsync -az --delete --exclude=/runs/ --exclude=/target/ -e "$RSH" "$tree/" "$DEST:$REMOTE/"
}

# Build the copied tree there, with the build's output in runs/build.log there.
build() {
  echo "instance $(instance): building $(remote 'head -n 1 SOURCE')" >&2
  if ! remote 'mkdir -p runs && cargo build --release --locked > runs/build.log 2>&1'; then
    remote 'tail -n 30 runs/build.log' >&2 || true
    echo "the build failed" >&2
    if [ "$command" = sync ]; then echo "fix it and run cloud/vast.sh sync, or cloud/vast.sh down" >&2; fi
    exit 1
  fi
}

rollback() {
  trap '' INT TERM HUP
  if [ -z "$rented" ]; then
    echo "no instance ID returned; check https://cloud.vast.ai/instances/ for a possible rental" >&2
    rmdir "$STATE" 2> /dev/null || true
    return
  fi
  # A signal can arrive between receiving the ID and saving it for a retry.
  [ -s "$STATE/id" ] || echo "$rented" > "$STATE/id" || true
  echo "start-up did not finish; destroying instance $rented" >&2
  down "$rented"
}

up() {
  if [ -f "$STATE/id" ]; then
    echo "instance $(cat "$STATE/id") exists; run cloud/vast.sh down first" >&2
    exit 1
  fi
  check_key
  local image offer status
  image=$(image)
  if [[ $image == ghcr.io/* && -z ${VAST_LOGIN:-} ]] && ! published "$image"; then
    echo "$image is not public: wait for the tools image workflow, make its package public, or set VAST_LOGIN" >&2
    exit 1
  fi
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
  # Reserve the directory before renting so two starts cannot overwrite one ID.
  mkdir -p runs
  mkdir "$STATE" || { echo "check $STATE and https://cloud.vast.ai/instances/ before retrying" >&2; exit 1; }
  rented=
  trap rollback EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap 'exit 129' HUP
  # Let create finish reporting the ID even if Ctrl-C reaches the whole group.
  rented=$(trap '' INT TERM HUP
    vastai create instance "$offer" --image "$image" --disk "$DISK" --ssh --direct \
    --label libafl-llm ${VAST_LOGIN:+--login "$VAST_LOGIN"} --raw | py '
import json, sys
try:
    ident = str(json.load(sys.stdin).get("new_contract") or "")
    if ident.isdecimal():
        print(ident)
except (ValueError, AttributeError):
    pass')
  [ -n "$rented" ] || exit 1
  echo "$rented" > "$STATE/id"
  echo "instance $rented: waiting until it runs" >&2
  for _ in $(seq 180); do
    status=$(field actual_status)
    case "$status" in
      running) break ;;
      exited | unknown | offline) echo "instance $rented is $status: $(field status_msg)" >&2; exit 1 ;;
    esac
    sleep 10
  done
  [ "$status" = running ]
  local ssh_error attempts=30
  until ssh_error=$(remote true 2>&1); do
    attempts=$((attempts - 1))
    if [ "$attempts" -eq 0 ]; then
      echo "instance $rented: SSH login failed: $ssh_error" >&2
      exit 1
    fi
    sleep 10
  done
  send
  remote "mkdir -p runs || exit 1; setsid nohup bash -l cloud/start.sh $(printf '%q' "$image") > runs/start.log 2>&1 < /dev/null &"
  echo "instance $rented: serving Ollama and pulling the model" >&2
  for _ in $(seq 120); do
    remote 'test -f runs/start.done' 2> /dev/null && break
    if remote 'test -f runs/start.failed' 2> /dev/null; then
      remote 'cat runs/start.failed' >&2
      exit 1
    fi
    sleep 10
  done
  remote 'test -f runs/start.done'
  remote 'cat runs/host.txt'
  build
  trap - EXIT INT TERM HUP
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
  remote "cp SOURCE runs/$name.source && cp runs/host.txt runs/$name.host.txt || exit 1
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

unconfirmed() {
  echo "instance $1 may still exist and bill: check https://cloud.vast.ai/instances/ and run cloud/vast.sh down again" >&2
  exit 1
}

down() {
  local id=$1 present
  [[ $id =~ ^[0-9]+$ ]] || { echo "invalid instance ID in $STATE/id; check https://cloud.vast.ai/instances/" >&2; exit 1; }
  if [ "$command" = down ]; then trap 'unconfirmed "$id"' INT TERM HUP; fi
  vastai destroy instance "$id" -y || true
  for _ in $(seq 30); do
    if present=$(listed "$id") && [ "$present" = no ]; then
      rm -rf "$STATE"
      echo "instance $id destroyed" >&2
      return 0
    fi
    sleep 2
  done
  unconfirmed "$id"
}

# Job names become file names there and here. Functions that rely on set -e are
# called on their own, since bash ignores set -e in a function called from && or if.
job() {
  case ${1:-} in . | .. | .vast) echo "reserved job name: $1" >&2; exit 2 ;; esac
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
      rsh
      "${SSH[@]}" -t "$DEST" "cd $REMOTE; exec bash -l"
    fi
    ;;
  status) vastai show instance "$(instance)" ;;
  down) id=$(instance); down "$id" ;;
  *) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
