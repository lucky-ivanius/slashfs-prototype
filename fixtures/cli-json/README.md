# Recorded `--json` event streams

Each `.jsonl` file is what the CLI writes to stdout under `--json` for one command and
outcome: one JSON event per line, every one with `"v"` and `"event"`, ending with one
`result` or `error`. A command that was killed, as `login-cancelled.jsonl` records, ends with
no final event. The CLI's contract is in `crates/cli/src/json.rs`, and ADR-0013 says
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
| `login-signed-in.jsonl` | `login`: the sign-in URL, then a sign-in that succeeds | `crates/cli/src/sign_in.rs`'s unit tests, against a fake Clerk and session store |
| `login-timed-out.jsonl` | `login` when nobody finishes signing in within 5 minutes | `crates/cli/src/sign_in.rs`'s unit tests, with a shorter wait |
| `login-not-invited.jsonl` | `login` for an account Clerk turns away for not being invited | `crates/cli/tests/login.rs`, running the binary |
| `login-cancelled.jsonl` | `login` killed while it waits, as Cancel in the App does. It has no final event | `crates/cli/tests/login.rs`, running the binary |
| `session-signed-in.jsonl` | `session` on a Mac with a session | `crates/cli/src/sign_in.rs`'s unit tests |
| `session-signed-out.jsonl` | `session` on a Mac with none | `crates/cli/tests/json.rs`, running the binary |
| `unknown-version.jsonl` | A stream of a major version the App doesn't know | Written by hand for the App's tests; no CLI writes it |

Each sign-in listens on its own port, with its own PKCE challenge and state, so the tests
check the sign-in URL in `open_url` and then compare the rest of the stream with the
recording's.

Change a recording only together with the code that writes it, and bump `v` for a change to
an event's shape.
