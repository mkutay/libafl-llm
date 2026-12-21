#!/bin/bash
# Build the cloud image from the committed HEAD and push it: cloud/image.sh REPOSITORY
# such as ghcr.io/OWNER/libafl-llm. The image holds exactly the commit's files,
# and its tag is the commit, so a run's host.txt names the exact code. Log in to
# the registry first (`docker login ghcr.io`).
set -euo pipefail
cd "$(dirname "$0")/.."
repository=${1:?usage: cloud/image.sh REPOSITORY}
if [ -n "$(git status --porcelain)" ]; then
  echo "commit or stash your changes first: the image must match a commit" >&2
  exit 1
fi
commit=$(git rev-parse HEAD)
image="$repository:${commit:0:12}"
context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT
git archive HEAD | tar -x -C "$context"
docker build --platform linux/amd64 -f "$context/cloud/Dockerfile" \
  --build-arg COMMIT="$commit" -t "$image" "$context"
docker push "$image"
echo "$image"
