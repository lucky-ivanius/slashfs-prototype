# Several writers Commit to a Drive at once, replacing the Writer Lease

Every Member, and every read-write Agent, can Commit to a Drive at any time. There is no Writer Lease. A Commit names the Head it started from, and the Coordinator moves the Head by compare-and-swap, as it does today (ADR-0003). When another Commit moved the Head first, the Client fetches the new Head and merges path by path against the Head both started from:

- A path that only one side changed takes that side's version, so changes to different files always merge.
- A path that both sides changed takes the version of the Commit that lands last, whether it is an edit, a delete or a rename. The Client then Commits again on top of the new Head.

Every mount follows the Head through Live Sync: the Drive's Durable Object pushes each Head move to its mounts, and a mount switches to the new Head for every path it has nothing Pending for. Nothing tells the writer whose version of a path was replaced.

## Considered Options

- **Keep one Writer Lease per Drive** (ADR-0011): rejected. A team of people and Agents can't wait for one another to hand over writing.
- **Conflict copies** (`notes (conflict, Bob).md`): rejected. They pile up in folders that Agents read, and nobody asks for them.
- **Merging lines inside text files**: rejected for now. Last Commit wins per path is simple to explain and to test.
- **An encrypted change log in the Durable Object, checkpointed to 0G**: rejected. Recent changes would live on our servers, and the Coordinator keeps no Drive content.

## Consequences

- This supersedes ADR-0011 and ADR-0012. Take-over, "Make writable here", the read-only reason "another Mac is writing" and the kept holder ID go.
- Every lost compare-and-swap costs one more 0G transaction, paid by the sponsor wallet.
- A rename against a concurrent edit is two paths. When the edit lands last, both the old and the new path exist afterwards.
- "Last" means last to reach the Coordinator, which can be up to one Commit (about 10 s) later than the last save.
- A replaced version can't be got back through the product. It stays in an older Manifest, since every past Head is a full version of the Drive, so a notice and a restore can be added later. In the alpha only one person's own Macs and Agents can collide; revisit this before shared Workspaces are switched on.
