# Workspace membership and new keys: flows

Draft from the grilling session on 2026-11-21, for #75. Terms follow
`GLOSSARY.md`. Clerk Organizations hold who is in a shared Workspace. The Coordinator holds the
sealed keys, and can't open them.

## Membership from Clerk

```mermaid
sequenceDiagram
  participant A as Admin's app
  participant C as Coordinator
  participant K as Clerk
  participant B as Bob's app
  A->>C: Add bob@example.com to the Workspace
  C->>K: Is the caller an org admin? Add Bob to the organization
  C->>A: Bob's public key
  A->>C: The Workspace Key, sealed to Bob
  B->>C: Mount a Drive in the Workspace
  C->>K: Bob's memberships (cache miss)
  C->>C: Cache them for 5 minutes
  C->>B: Head, wrapped Drive Key, Bob's sealed Workspace Key
  Note over K: Later, an admin removes Bob (in the app or in Clerk's dashboard)
  K-->>C: Webhook: organizationMembership.deleted
  C->>C: Drop Bob from the cache, mark the Workspace as needing a new key
  C-->>B: Live Sync: you were removed
  B->>B: Unmount the Workspace's Drives, forget their keys
  B--xC: Head, keys and Commits: refused
```

- **Every request is checked.** The Coordinator checks membership on every request, from its
  cache. It never relies on the sign-in token for membership.
- **The cache lasts 5 minutes.** Clerk delivers webhooks at least once, but in no set order. If a
  webhook is lost, a removal still takes effect within 5 minutes.

## Making the new key

```mermaid
sequenceDiagram
  participant C as Coordinator
  participant M as First remaining Member's app
  participant O as Other Members' apps
  participant Z as 0G Storage
  Note over C: The Workspace is marked as needing a new key, at generation n
  C-->>M: Live Sync: make generation n+1
  C-->>O: Live Sync: make generation n+1
  M->>M: New Workspace Key; for each Drive, a new Drive Key with generation n encrypted under it
  M->>M: Seal the new Workspace Key to each remaining Member
  M->>M: Seal each new Drive Key to the Agents that use that Drive
  M->>C: Store generation n+1 (only if the Workspace is still at n)
  C->>C: Accept the first; now at n+1
  O->>C: Store generation n+1
  C-->>O: Refused, already at n+1; fetch it instead
  O->>C: A Commit sealed with generation n
  C-->>O: Refused: use n+1
  O->>O: Encrypt the Pending data again under n+1, Commit again
  M->>Z: New Packs use generation n+1
```

- **Who makes it.** The app of any remaining Member can make the new generation. The first to
  store it wins, and the others fetch it. A removal made in Clerk's dashboard needs no particular
  device.
- **Before it's made.** Until some app stores generation n+1, Commits keep using generation n. The
  removed Member is already refused by the Coordinator, so they get none of them.
- **Writes during the switch.** A writer that was still on generation n loses nothing. Its Pending
  data is still in RAM (ADR-0005), so it encrypts it again under the new key and Commits again.
- **Removing an Agent** works the same way. In a personal Workspace, the only app that can make
  the new generation is the owner's.
- **Nothing is encrypted again.** Old Packs stay under the old generations, and every newer key
  opens the older ones.
