# Recorded `--json` event streams

Each `.jsonl` file is what the CLI writes to stdout under `--json` for one command and
outcome: one JSON event per line, every one with `"v"` and `"event"`, ending with one
`result` or `error`. The CLI's contract is in `crates/cli/src/json.rs`, and ADR-0013 says
why the Apps read it.

Two test suites read these files:

- The CLI's Rust tests compare its output with them, so a change to the contract fails there
  first.
- The macOS App's Swift tests replay them through a fake `slashfs`, so updating a recording
  runs the App against the new stream.

| File | What it records | Checked by |
| :-- | :-- | :-- |
| `status-empty.jsonl` | `status` with nothing mounted | `crates/cli/tests/json.rs`, running the binary |
| `status-drives.jsonl` | `status` with two answering Drives and one that isn't answering | `crates/cli/src/json.rs`'s unit test, which builds the result from status reports |
| `error-json-unsupported.jsonl` | `cat`, which has no `--json` output yet | `crates/cli/tests/json.rs`, running the binary |
| `unknown-version.jsonl` | A stream of a major version the App doesn't know | Written by hand for the App's tests; no CLI writes it |

Change a recording only together with the code that writes it, and bump `v` for a change to
an event's shape.
