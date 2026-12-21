# Running on a rented GPU (Vast.ai)

`Dockerfile` describes a tools image for a Linux x86_64 GPU host:
- the official Lean kernel with coverage, built from the fork as in the main README;
- Nanoda, and con-leche from the Lean 4.36.0 release;
- LLVM 18's profile tools, Ollama 0.40.16 and Rust.

The workflow `.github/workflows/tools.yml` builds the image whenever `Dockerfile` changes on `main` and pushes it to `ghcr.io/mkutay/libafl-llm-tools`. The tag is the first 16 hex digits of the file's SHA-256, and a tag is never rebuilt, so each tag names one build.

libafl-llm itself is not in the image. `vast.sh` rents an instance of the image that matches this checkout's `Dockerfile`, copies the working tree there and runs `start.sh`, which serves Ollama, pulls `gemma4:12b-it-q4_K_M`, checks the model's digest and describes the host in `runs/host.txt`. It then builds libafl-llm. Jobs run on the instance, and their outputs are copied back.

**Results from different platforms are not comparable.** A Linux build of the kernel has its own region catalog. A CUDA GPU gives different replies than Apple's GPU for the same prompt and seed, and the host's CPU affects the checker deadline. So run every arm of a comparison, and its references, on one instance, and compare them only with each other.

## One-time setup

1. Install the CLI (`uv tool install vastai` or `pip install vastai`). Save an API key from the console with `vastai set api-key KEY`, and register your SSH public key's contents, not its path: `vastai create ssh-key "$(awk '{print $1, $2}' ~/.ssh/id_ed25519.pub)"`. Check it with `vastai show ssh-keys`.
2. Install rsync 3.1 or later; on a Mac, Homebrew's `rsync`.
3. After the workflow first pushes the image, make the `libafl-llm-tools` package public in its GitHub settings. Otherwise set `VAST_LOGIN='-u USER -p TOKEN ghcr.io'`, with a token that can only read packages, so that Vast can pull it.

SSH uses `~/.ssh/id_ed25519` by default. To use another key, set `VAST_KEY` to its private key path and register the corresponding public key with Vast. SSH authentication never prompts. If the key has a passphrase, keep its `.pub` file alongside it and load the key into your SSH agent before running `up`. For the default key, run `ssh-add --apple-use-keychain ~/.ssh/id_ed25519` on macOS or `ssh-add ~/.ssh/id_ed25519` elsewhere. A key without a passphrase works without an agent.

## Running

```sh
cloud/vast.sh up        # rents the cheapest matching RTX 4090 offer (VAST_QUERY overrides)
cloud/vast.sh run typed-1 'target/release/libafl-llm fuzz --arm typed --lean "$LIBAFL_LLM_LEAN" \
  --nanoda "$LIBAFL_LLM_NANODA" --con-leche "$LIBAFL_LLM_CON_LECHE" --llvm "$LIBAFL_LLM_LLVM" \
  --output runs/typed-1'
cloud/vast.sh down      # destroys the instance; copy back anything you need first
```

Before contacting Vast, `up` checks that the key works without a prompt and refuses an image that ghcr.io does not serve yet. Once the instance is running, `up` tries SSH up to 30 times. If all attempts fail, it prints the last error and skips the copy.

If startup fails or you interrupt it, even during the first build, `up` requests destruction and checks that the instance has left the account. If creation returns no ID or destruction cannot be confirmed, check the [Vast console](https://cloud.vast.ai/instances/) for a billable instance. A failed `sync` leaves the instance rented so you can retry.

A job runs in a login shell in `/opt/libafl-llm` on the instance. There the tool paths are in `LIBAFL_LLM_LEAN`, `LIBAFL_LLM_NANODA`, `LIBAFL_LLM_CON_LECHE` and `LIBAFL_LLM_LLVM`, and Ollama serves one request at a time. `run NAME` waits for the job and copies back `runs/NAME`, with the job's log, exit status and host description. It also copies back `runs/NAME.source`, which names the commit and lists uncommitted changes. If `run` stops, the job goes on; `wait NAME` resumes waiting. After changing the code, `sync` copies and builds it again; `push` copies other local files, such as a run folder's driver.

Billing runs until `down`: storage from creation, and the GPU while the instance runs. Stopping an instance does not end storage charges. `down` checks that the instance has left the account; if it reports otherwise, destroy it in the console.
