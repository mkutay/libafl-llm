# Nanoda adapter

`nanoda-probe` runs [Nanoda](https://github.com/ammkrn/nanoda_lib) as a checker for `libafl-llm`. It pins Nanoda at revision `7aa17cf6d5aca6a298db935f5a317076db2d1e25` through its own manifest and lockfile, and keeps Nanoda's release profile (`opt-level = 3`, overflow checks, LTO). The main crate does not link to Nanoda.

```sh
cargo build --release --locked   # from this directory; add --offline once dependencies are cached
```

`nanoda-probe CONFIG_JSON` reads a Nanoda configuration, parses the export it names and checks every declaration. It catches panics at each stage and prints a marker, so the outcomes stay distinct:

| Exit | Stdout markers | Meaning |
| --- | --- | --- |
| 0 | `NANODA_PROBE parsed`, `NANODA_PROBE accepted` | every declaration was accepted |
| 20 | `NANODA_PROBE parsed`, `NANODA_PROBE checking_panic` | a panic while checking; Nanoda's usual way of refusing an ill-typed term |
| 11 | none | the configuration or export could not be read, or it skips axioms |
| 12 | none | a panic while parsing |
| 10 | none | wrong usage |
| 2 | none | Nanoda itself declined the export while parsing: a duplicate row (`not supported by this checker`, which `libafl-llm` records as unsupported) or ids out of order (recorded as unknown) |

`nanoda-probe --version` prints the adapter and Nanoda revisions, which `libafl-llm` requires to match its pin.

`libafl-llm` writes the configuration for each input: one thread, a 32 MiB stack, no permitted axioms, and the natural-number and string extensions.
