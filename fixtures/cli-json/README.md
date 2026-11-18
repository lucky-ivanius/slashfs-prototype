# Recorded `--json` event streams

Each `.jsonl` file is what the CLI writes to stdout under `--json` for one command and
outcome: one JSON event per line, every one with `"v"` and `"event"`, ending with one
`result` or `error`. A command that was killed, as `login-cancelled.jsonl` records, ends with
no final event, and so does `status --watch`, which runs until it is killed. The CLI's contract is in `crates/cli/src/json.rs`, and ADR-0013 says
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
| `status-watch-commit.jsonl` | `status --watch` while a Commit runs and then lands: one `status` event per change | `crates/cli/src/watch.rs`'s unit tests, which feed it status reports |
| `status-watch-blocked.jsonl` | `status --watch` while another Mac takes the Writer Lease over, and the Drive turns read-only and blocked | `crates/cli/src/watch.rs`'s unit tests |
| `drive-list.jsonl` | `drive list` with four Drives: mounted or not, with "Mount at login" on or off | `crates/cli/src/drive_cmd.rs`'s unit tests, against a local fake Relayer |
| `drive-list-empty.jsonl` | `drive list` for an account with no Drives | `crates/cli/src/drive_cmd.rs`'s unit tests |
| `drive-list-no-master-key.jsonl` | `drive list` on a Mac with no Master Key for the account's Drives | `crates/cli/src/drive_cmd.rs`'s unit tests |
| `drive-list-not-signed-in.jsonl` | `drive list` on a Mac that isn't signed in | `crates/cli/tests/json.rs`, running the binary |
| `error-json-unsupported.jsonl` | `cat`, which has no `--json` output yet | `crates/cli/tests/json.rs`, running the binary |
| `login-signed-in.jsonl` | `login`: the sign-in URL, then a sign-in that succeeds | `crates/cli/src/sign_in.rs`'s unit tests, against a fake Clerk and session store |
| `login-timed-out.jsonl` | `login` when nobody finishes signing in within 5 minutes | `crates/cli/src/sign_in.rs`'s unit tests, with a shorter wait |
| `login-cancelled.jsonl` | `login` killed while it waits, as Cancel in the App does. It has no final event | `crates/cli/tests/login.rs`, running the binary |
| `session-signed-in.jsonl` | `session` on a Mac with a session | `crates/cli/src/sign_in.rs`'s unit tests |
| `session-signed-out.jsonl` | `session` on a Mac with none | `crates/cli/tests/json.rs`, running the binary |
| `init-first-drive.jsonl` | `init` on a Mac with no Master Key, for an account with no Drives: the one `recovery_phrase` event, then the `result` naming the Drive | `crates/cli/src/setup_cmd.rs`'s unit tests, with a fixed Master Key |
| `init-another-drive.jsonl` | `init` on a Mac that is set up: the `result`, with no phrase | `crates/cli/src/setup_cmd.rs`'s unit tests |
| `init-invalid-name.jsonl` | `init` with a name that can't be a Drive's name | `crates/cli/tests/json.rs`, running the binary |
| `init-name-taken.jsonl` | `init` with the name of a Drive the user already has | `crates/cli/src/setup_cmd.rs`'s unit tests |
| `init-not-signed-in.jsonl` | `init` on a Mac that isn't signed in | `crates/cli/tests/json.rs`, running the binary |
| `init-no-master-key.jsonl` | `init` on a Mac with no Master Key, for an account that has Drives | `crates/cli/src/setup_cmd.rs`'s unit tests |
| `recover-recovered.jsonl` | `recover` given `init-first-drive.jsonl`'s phrase on stdin | `crates/cli/src/setup_cmd.rs`'s unit tests |
| `recover-invalid-word.jsonl` | `recover` given that phrase with its third word mistyped: the `error` gives the word's place as `word` | `crates/cli/src/setup_cmd.rs`'s unit tests |
| `recover-wrong-phrase.jsonl` | `recover` given a valid phrase that opens none of the account's Drives | `crates/cli/src/setup_cmd.rs`'s unit tests |
| `recover-nothing-to-recover.jsonl` | `recover` for an account with no Drives | `crates/cli/src/setup_cmd.rs`'s unit tests |
| `recover-not-signed-in.jsonl` | `recover` on a Mac that isn't signed in, with a phrase on stdin that it never reads | `crates/cli/tests/json.rs`, running the binary |
| `unknown-version.jsonl` | A stream of a major version the App doesn't know | Written by hand for the App's tests; no CLI writes it |

Each sign-in listens on its own port, with its own PKCE challenge and state, so the tests
check the sign-in URL in `open_url` and then compare the rest of the stream with the
recording's.

The Recovery Phrase in `init-first-drive.jsonl` is of a fixed Master Key that only the tests
use. The phrase is the only secret any recording holds, and no event but `recovery_phrase`
ever carries one.

Change a recording only together with the code that writes it. A new event, error code or
optional field keeps `v`, since readers ignore what they don't know; bump `v` for a change to
an event's shape.
