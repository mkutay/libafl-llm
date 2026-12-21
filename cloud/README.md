# A development session on Vast.ai

Rent one GPU, download Gemma once, and reuse the instance for a series of builds
and jobs. Run the commands below from the repository root.

## Setup

Install uv, OpenSSH, and rsync 3.1 or newer (on macOS, `brew install uv rsync`).
The script uses uv to run the pinned Vast Python SDK. Install the Vast CLI for
account setup, save your API key, and register the contents of your public key.

```sh
uv tool install vastai
vastai set api-key KEY
vastai create ssh-key "$(awk '{print $1, $2}' ~/.ssh/id_ed25519.pub)"
```

You can also set `VAST_API_KEY`. SSH uses `~/.ssh/id_ed25519` unless you set
`VAST_KEY` to another private key path. For a passphrase-protected key, keep
the matching `.pub` file beside it and run `ssh-add ~/.ssh/id_ed25519` or,
on macOS, `ssh-add --apple-use-keychain ~/.ssh/id_ed25519`.

The [tools workflow](../.github/workflows/tools.yml) publishes
`ghcr.io/mkutay/libafl-llm-tools` with the first 16 hex digits of the
[Dockerfile](Dockerfile)'s SHA-256 as its tag. Make the GitHub package public
after the first push. `up` checks the tag before renting. Use `VAST_IMAGE` to
override the image or `VAST_LOGIN` for a private registry.

## Run a session

```sh
scripts/vast.py up
scripts/vast.py run typed-1 'target/release/libafl-llm fuzz --arm typed --lean "$LIBAFL_LLM_LEAN" \
  --nanoda "$LIBAFL_LLM_NANODA" --con-leche "$LIBAFL_LLM_CON_LECHE" --llvm "$LIBAFL_LLM_LLVM" \
  --output runs/typed-1'
scripts/vast.py sync       # after edits, copy the tree and rebuild
scripts/vast.py status
scripts/vast.py stop       # optional break
scripts/vast.py start      # reuse the disk, check and warm the model again
scripts/vast.py down       # permanently destroy the instance and disk
```

`up` chooses the cheapest matching RTX 4090 with a 50 GB disk. Override the
offer filter with `VAST_QUERY` and the disk size with `VAST_DISK`. The first
startup can take an hour. The release build runs alongside the model download,
digest check, and warm-up. If startup fails before preparation succeeds, `up`
destroys the rental. If only the build fails, the instance keeps billing while
you fix the code and run `sync` or `down`.

`sync` sends tracked and unignored files, preserving remote `runs/` and `target/`.
Use `push PATH...` or `pull PATH...` for individual repository paths. Use `ssh`
for a login shell in `/opt/libafl-llm` or `ssh COMMAND` to run a command there.

Give each job a fresh name and write its outputs under `runs/NAME/`. Jobs run
detached on the host. By default `run` waits, copies the outputs, log, script,
PID, exit status, source changes and host record, then returns the job's exit
status. Use `--detach` to return immediately and `--concurrent` to allow overlap.
After a disconnect or failed copy, run `scripts/vast.py wait NAME` to resume.

`status` shows a job as `finished` once it writes an exit status. Until then,
the job is `running` while its PID still belongs to the job script and `lost`
otherwise. For a lost job, `wait NAME` copies whatever remains, warns that
the outputs are partial, and exits with code 1. For both finished and lost
jobs, a clean rsync dry run creates `runs/NAME.copied` and `status` shows
`copied`.

**Compare cloud results only with each other.** Run all arms and references on
one instance. Coverage regions, model replies and checker deadlines depend on
the platform and hardware.

## Costs and safeguards

Storage bills from creation, GPU time from `running`, and downloads inside the
container by the GB. The model alone is about 8 GB. `status` reports the change
in account credit since `up`, including bandwidth and any other account activity.

The watchdog checks every five minutes and stops the instance after three idle
hours. Set `up --idle-hours H` to change this or use zero to disable it. Running
jobs, interactive SSH, recent commands, preparation and job completion count
as activity. Check `status` for the latest watchdog decision. Without Vast's
container credentials, idle stop is disabled.

A stopped instance still bills for storage. It can resume only if the same GPU
is free. `stop` refuses while a job is running. `down` also refuses if any
finished or lost job lacks a verified copy or if it cannot check jobs over
SSH. Copy results before stopping. If the instance is already stopped, use
`start` to check it again. **Use `--force` only if you accept losing work.**

Keep the local `runs/.vast/` directory until `down` confirms removal. If creation
returns no ID or removal cannot be confirmed, check the
[Vast console](https://cloud.vast.ai/instances/) for a billable rental.
