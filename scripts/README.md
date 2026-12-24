# Running on a rented GPU

We rent one Vast.ai GPU, download Gemma once and reuse the instance for a series of builds and jobs. The startup script checks the digest in [ollama.json](../ollama.json) and warms the model with the CLI's default context size. Run these commands from the repository root.

## Instance setup

Install uv, OpenSSH and rsync 3.1+ (on macOS, `brew install uv rsync`). Then give the Vast CLI your API key and the contents of your public key:

```sh
uv tool install vastai
vastai set api-key KEY
vastai create ssh-key "$(awk '{print $1, $2}' ~/.ssh/id_ed25519.pub)"
```

SSH uses `~/.ssh/id_ed25519`, or the key at `VAST_KEY`; add a key with a passphrase to your agent with `ssh-add` and keep its `.pub` file beside it. The [tools workflow](../.github/workflows/tools.yml) publishes the image `ghcr.io/mkutay/libafl-llm-tools`, tagged with the hash of [`scripts/Dockerfile`](Dockerfile). Make the package public after its first push, or set `VAST_LOGIN`.

## Session

```sh
scripts/vast.py up
scripts/vast.py run typed-1 'target/release/libafl-llm fuzz --arm typed --output runs/typed-1'
scripts/vast.py sync       # after edits, copy the tree and rebuild
scripts/vast.py status
scripts/vast.py stop       # optional break
scripts/vast.py start      # reuse the disk, check and warm the model again
scripts/vast.py down       # permanently destroy the instance and disk
```

`up` rents the cheapest RTX 4090 with a 50 GB disk (`VAST_QUERY` and `VAST_DISK` change this). It builds the tree while it downloads and warms up the model, which can take an hour. If startup fails, it destroys the rental. If only the build fails, the instance keeps billing until you fix the code and run `sync` (which keeps the remote `runs/` and `target/`) or `down`.

Give each job a new name and write its outputs under `runs/NAME/`. `run` waits for the job and copies its outputs, log and records back; `--detach` returns at once, `--concurrent` lets jobs overlap and `wait NAME` resumes after a disconnect. `push`, `pull` and `ssh` reach the instance directly.

**Compare cloud results only with each other.** Run all arms and references on one instance, since regions, model replies and checker times depend on the platform.

## Costs and safeguards

Storage bills from creation, the GPU while it runs and downloads by the GB; the model alone is about 8 GB. `status` shows the credit spent since `up`. A watchdog stops the instance after three idle hours (`up --idle-hours H`, or 0 to disable it). A stopped instance still bills for storage and resumes only if its GPU is free. `stop` refuses while a job runs and `down` while a job's outputs are not copied back; **use `--force` only if you accept losing work.** Keep `runs/.vast/` until `down` confirms removal, and if it can't, check the [Vast console](https://cloud.vast.ai/instances/).
