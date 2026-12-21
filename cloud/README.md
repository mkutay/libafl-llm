# Running on a rented GPU (Vast.ai)

`Dockerfile` packages the whole stack for a Linux x86_64 GPU host:
- the official Lean kernel with coverage, built from the fork as in the main README;
- Nanoda, and con-leche from the Lean 4.36.0 release;
- LLVM 18's profile tools, Ollama 0.40.16 and libafl-llm.

When an instance starts, `start.sh` serves Ollama, pulls `gemma4:12b-it-q4_K_M` and checks the model's digest. It writes the host's description, including the image's commit, to `runs/host.txt`. `vast.sh` rents one instance, runs jobs on it, copies their outputs back and destroys it.

**Results from different platforms are not comparable.** A Linux build of the kernel has its own region catalog. A CUDA GPU gives different replies than Apple's GPU for the same prompt and seed, and the host's CPU affects the checker deadline. So run every arm of a comparison, and its references, from the same image on one instance, and compare them only with each other. Each run records `host.txt`.

## One-time setup

1. Install the CLI (`uv tool install vastai` or `pip install vastai`). Save an API key from the console with `vastai set api-key KEY`, and register your SSH public key's contents, not its path: `vastai create ssh-key "$(awk '{print $1, $2}' ~/.ssh/id_ed25519.pub)"`. Check it with `vastai show ssh-keys`.
2. Log in to GitHub's registry with a token that can write packages: `gh auth refresh -s write:packages`, then `gh auth token | docker login ghcr.io -u OWNER --password-stdin`.
3. Build and push the image: `cloud/image.sh ghcr.io/OWNER/libafl-llm`. It builds the committed HEAD, so commit first. This needs Docker with `linux/amd64` builds; the first build compiles Lean and takes about an hour under emulation on an Apple computer. The script prints the image name to use as `VAST_IMAGE`. A new package is private: make it public in its GitHub settings, or set `VAST_LOGIN='-u OWNER -p TOKEN ghcr.io'` so that Vast can pull it with a token that can only read packages.

## Running

```sh
export VAST_IMAGE=ghcr.io/OWNER/libafl-llm:COMMIT
cloud/vast.sh up        # rents the cheapest matching RTX 4090 offer (VAST_QUERY overrides)
cloud/vast.sh run typed-1 'target/release/libafl-llm fuzz --arm typed --lean "$LIBAFL_LLM_LEAN" \
  --nanoda "$LIBAFL_LLM_NANODA" --con-leche "$LIBAFL_LLM_CON_LECHE" --llvm "$LIBAFL_LLM_LLVM" \
  --output runs/typed-1'
cloud/vast.sh down      # destroys the instance; copy back anything you need first
```

The job runs in a login shell on the instance, which reads `profile.sh`: the tool paths are in `LIBAFL_LLM_LEAN`, `LIBAFL_LLM_NANODA`, `LIBAFL_LLM_CON_LECHE` and `LIBAFL_LLM_LLVM`, and Ollama serves one request at a time. `run NAME` waits for the job and copies `runs/NAME` back, with the job's log, exit status and host description. `push` copies local files, such as a run folder's driver, to the instance.

Billing runs until `down`: storage from creation, and the GPU while the instance runs. Stopping an instance does not end storage charges. `down` checks that the instance has left the account; if it reports otherwise, destroy it in the console.
