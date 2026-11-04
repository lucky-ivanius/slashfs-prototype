# Manifest references into the same Commit are Pack-relative

A Manifest node that points at a Chunk or node in its own Commit stores "n Packs before the Pack that holds me" plus the offset and length, not the target Pack's transaction sequence number. References to Chunks reused from an earlier Commit stay absolute. 0G's Flow contract assigns a Pack's sequence number only when the Commit's transaction lands, and other users submit to the same Flow all the time, so the client cannot know or reserve the numbers while it seals the nodes. All of a Commit's Packs go in one `batchSubmit` (ADR-0004), which gives them consecutive sequence numbers, and children are appended before their parents, so the count back is always defined.

## Considered Options

- **Reserve sequence numbers before sealing**: rejected. The Flow contract has no reservation, and reading the current submission count races with every other submitter.
- **One transaction per Pack, sealing parents after their children land**: rejected. It adds a receipt wait per Pack that ADR-0004 removed, and a deep tree would need one round per level.

## Consequences

- A reader resolves a reference against the sequence number of the Pack it read the node from, so nodes are read with their location, not on their own.
- The client checks that a Commit's sequence numbers come back consecutive and refuses the Commit otherwise.
- Both kinds of reference encode to the same width, so a node's size, and so the Pack it lands in, is known before its references are filled in.
- This is the on-wire Manifest format. Once Drives exist on 0G, changing it needs a format version.
