# The Relayer is renamed the Coordinator and keeps all its jobs

The Cloudflare Worker that checks sign-in, keeps each Drive's Head and wrapped keys, and pays for 0G transactions is called the Coordinator. With Workspaces, Agents and Live Sync it does far more than relay transactions, and 0G Storage V2 already calls its own upload service a "relayer". The folder becomes `coordinator/`, the Workers `slashfs-coordinator-dev` and `slashfs-coordinator`, and `SLASHFS_RELAYER_URL` becomes `SLASHFS_COORDINATOR_URL`. Rust and Swift names follow.

## Considered Options

- **Split it into a Coordinator for Drive state and a Relayer that only pays for transactions**: rejected. Two Workers and a service binding between them, with every Commit crossing both, for no change users would see.

## Consequences

- ADRs 0001 to 0013 keep the word Relayer, because they record what was decided then.
- Nothing runs on mainnet yet, so the Workers can be renamed without a migration.
