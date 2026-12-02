# One CLI for macOS and Linux, with the Network from `SLASHFS_NETWORK`

The `slashfs` CLI has one command tree on macOS and Linux: `login`, `logout`, `whoami`, `mount`, `unmount`, `status`, `recovery-key show` and `restore`, `completions` and `version`, with the global flags `-q` and `-y`. Both OSes parse the same tree. A person signs in with their own account wherever the OS has a secret store for the session, and an Agent signs in with `SLASHFS_AGENT_TOKEN` on both. This replaces the flat macOS command list and the Linux CLI that had only `mount`, `status` and `unmount` (ADR-0013, ADR-0023).

The CLI is a front end over `slashfs-client`, as the macOS app is. It keeps only the clap definitions, its wording, prompts, opening the browser, and reading environment variables. Everything else, such as deciding whether a command runs as an Agent or as the account, seeding a Drive and mounting, lives in `slashfs-client`, so the app and the CLI share it and can't drift apart.

The Network comes only from `SLASHFS_NETWORK`, which accepts exactly `mainnet` and `testnet`. Unset means the build default: mainnet for a build with the `mainnet` feature, which the published binaries have, and testnet otherwise. Any other value, an empty one included, stops the command with an error that names the two allowed values.

## Considered Options

- **A `--network` flag on every command**: rejected. Every command repeated it, and a script that forgot it once went to the build default. An environment variable is set once per shell or sandbox.
- **Fall back to the build default when `SLASHFS_NETWORK` has an unknown value**: rejected. A typo such as `mainet` would quietly send a command to the other Network, where the Drives aren't.
- **A CLI per OS, sharing only `slashfs-client`**: rejected. The two trees had already drifted, and a person couldn't use their account on Linux at all.

## Consequences

- `recover`, the old flat `login` and `recovery-key`, and `--network` are gone, with no aliases, so scripts that used them must change. `init`, `seed` and `cat` stay until #111 replaces them, also with no aliases.
- On Linux, account commands fail until the Secret Service store lands (ADR-0024), with a message that no secret store is available and a suggestion to use `SLASHFS_AGENT_TOKEN`.
- `unmount` and `status` act on each mount's own Network and print it, so changing `SLASHFS_NETWORK` never strands a mounted Drive.
- CI runs `--help` for every command on both OSes, through `scripts/cli-help.sh`, so a command that can't print its help on either OS fails CI.
