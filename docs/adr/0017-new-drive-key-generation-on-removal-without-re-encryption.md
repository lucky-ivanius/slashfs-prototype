# A removal starts a new Drive Key Generation, and nothing is encrypted again

When a Member leaves a Workspace, the Coordinator refuses them at once: no Head, no keys, no Commits. Their mounts are told through Live Sync, and unmount and forget the keys. The Workspace is then marked as needing a new generation. The first remaining Member's app to see that makes a new Workspace Key and, for every Drive in the Workspace, a new Drive Key with the previous generation encrypted under it. It seals the new Workspace Key to the remaining Members and each new Drive Key to the Drive's Agents, and stores it all only if the Workspace is still at the old generation. Other apps fetch it instead. Removing an Agent does the same for each Drive the Agent used, and leaves the Workspace Key as it is, because the Agent never had it.

A Commit names the generation it was sealed with, and the Coordinator refuses to move the Head for an older one. The writer seals its Pending data again under the new generation and Commits again, so nothing is lost (ADR-0005). The Chunk ID key comes from the Drive's first generation and never changes, so deduplication keeps working. Chunk IDs exist only inside encrypted Manifest nodes, so a removed Member never learns new ones.

## Considered Options

- **Encrypt the whole Drive again under a new key**: rejected. V1 can't delete the old Packs, so anyone who kept an old key could still read them. It would also cost a full upload of the Drive.
- **Keep the same key and rely on the Coordinator refusing the removed Member**: rejected. Packs on 0G are public, so anyone who kept the key could read every new Commit.

## Consequences

- A removed Member who deliberately kept a key can read the Drive as it was before the removal, for as long as 0G keeps the Packs. Any Member could also have copied the files.
- A new Member can read the Drive's whole history, including files deleted before they joined, because the newest generation opens every older one.
- Until some app makes the new generation, Commits stay on the old one. The removed Member is already refused by the Coordinator, so they get none of them.
- Packs keep the Drive ID as their 0G tag, so a removed Member can still see from the chain when, and how much, the Drive is written.
- Rebuilding a Head from the chain (SPEC §5.2) must accept only a Manifest sealed with the newest generation, so a removed Member can't plant one sealed with an old key.
