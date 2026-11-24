# Drive names are sealed with the wrapped Drive Key, and ownership lives in the Drive's Durable Object

Partly superseded by [ADR-0016](0016-workspaces-are-clerk-organizations-with-keys-in-the-coordinator.md): the wrapped Drive Key still seals the Drive's name, but it is wrapped under its Workspace Key, bound to the Workspace, the Drive ID and the Drive Key Generation. A Drive belongs to a Workspace rather than to the user who made it, and the Workspace's Durable Object lists its Drives in place of the per-user one.

`slashfs seed` and `slashfs mount` open a Drive by its name, so the client must turn a name into a Drive ID, a Drive Key and a Head. That must also work after the Keychain loses the Master Key and on a new Mac, so the name can't live only on the Mac. It can't reach the Relayer in plaintext either (SPEC §10).

So the wrapped Drive Key seals the name too: `XChaCha20-Poly1305(HKDF(Master Key, "slashfs/v1/drive-key-wrap"), Drive Key || name)`, with the Drive ID as associated data. To open a Drive by name, the client lists the account's Drives, unwraps each one, and picks the name. The Relayer only ever holds the sealed bytes and the Head.

Each Drive's Durable Object also records the Clerk user that created it, and acts only for that user. A per-user Durable Object lists the user's Drive IDs, so a new Mac can find them. It only says where to look: the Drive's own Durable Object decides who owns it.

## Considered Options

- **Name in the root Manifest node**: rejected. A Drive has no Manifest until its first Commit, and reading names would mean a 0G fetch per Drive.
- **Name in the Keychain only**: rejected. It is lost along with the Master Key, which is the case the Recovery Phrase exists for.
- **A separately sealed name next to the wrapped key**: rejected. It gives the Durable Object a third value with no gain. One sealed value holds everything the Master Key unlocks.
- **Ownership in the per-user list alone**: rejected. Drive IDs are public in 0G tags, so anyone could add another user's Drive ID to their own list.

## Consequences

- The associated data binds a wrapped key to its Drive: the Relayer can't pass one Drive's key off as another's.
- Opening a Drive costs one unwrap per Drive in the account, which is negligible. Each account has at most 100 Drives.
- Renaming a Drive means re-wrapping its key. Nothing in the MVP renames a Drive.
- A Drive another account owns answers exactly like a Drive that doesn't exist.
