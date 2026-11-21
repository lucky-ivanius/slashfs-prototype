# The launchd agent keeps its Writer Lease holder ID across restarts

Superseded by [ADR-0014](0014-several-writers-replace-the-writer-lease.md).

> Amended by [ADR-0013](0013-macos-app-runs-the-client-in-process.md): the launchd job now runs the macOS app, which keeps the holder ID in its own Keychain group, and `slashfs agent` leaves the CLI. The reasoning below still holds.

`slashfs agent install <drive>` installs a launchd agent that mounts a Drive at every login and starts the client again if it is killed (issue #13). Under ADR-0011 each mount makes a random holder ID, so a restarted client finds its own lease held by the killed run and mounts read-only until that lease expires. A read-only mount stays read-only until it is mounted again, so one crash would leave the Drive read-only for the rest of the session.

The agent therefore keeps one holder ID per job in the Keychain (service `com.slashfs.agent-lease-holder`, account the job's label) and claims the lease with it on every start. A restart after a kill gets the lease back at once and mounts read-write. If another Mac took the Drive over while the client was down, the claim says so, and the restart mounts read-only as before. `slashfs agent uninstall` deletes the holder IDs with the jobs.

This reopens the option ADR-0011 rejected, "one holder ID per Mac, kept in the Keychain", in a narrower form. The rejection was that two mounts or a `seed` on one Mac would share an identity and race for the Head. Here only the agent's own job uses the ID. launchd runs at most one copy of a job, a terminal `slashfs mount` and `slashfs seed` still make random IDs, and the status socket stops a second mount of the Drive on the Mac.

## Considered Options

- **Restart read-only and wait for the lease** (ADR-0011 as written): rejected. The Drive is back at once but read-only until the user remounts it, which defeats a supervisor.
- **Restart with `--take-over`**: rejected. Against a Mac that is really writing, it takes the Drive from that Mac at every login.
- **Keep the ID in a file**: rejected. It lets whoever reads the file move the Drive's Head while signed in as the user. The Keychain keeps it with the session and the Master Key.

## Consequences

- A killed agent comes back read-write within launchd's restart delay (about 10 s), with what it had Pending lost.
- A terminal `slashfs mount` after a crash still mounts read-only until the old lease expires, as ADR-0011 says.
- The holder ID is a credential only together with the user's sign-in session, which lives in the same Keychain.
