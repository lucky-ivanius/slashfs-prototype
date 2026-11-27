# Workspaces are Clerk Organizations, and their keys stay sealed in the Coordinator

Clerk holds who belongs to a Workspace. A personal Workspace is a Clerk personal account, and a shared Workspace is a Clerk Organization, whose `org:admin` members are its Admins. Clerk can't hold keys, because it is not end-to-end encrypted, so keys live in the Coordinator, sealed so that it can't open them:

- Each account has an X25519 key pair, derived from the Master Key with HKDF. Its public half goes to the Coordinator at first sign-in.
- Each Workspace has a Workspace Key. In a personal Workspace it is wrapped under the Master Key. In a shared Workspace it is sealed to each Member's public key with HPKE (RFC 9180: DHKEM X25519, HKDF-SHA256, ChaCha20-Poly1305), with the Workspace ID and Drive Key Generation in the HPKE `info`.
- Each Drive Key is wrapped under its Workspace Key with XChaCha20-Poly1305, bound to the Drive ID, and still seals the Drive's name (ADR-0009).

The Coordinator checks membership on every request from its own cache. On a miss it asks Clerk's Backend API for the account's memberships and keeps them for 5 minutes, and Clerk's `organizationMembership.deleted` webhook drops an entry at once. It never takes membership from a sign-in token: the Client signs in through Clerk OAuth, whose access tokens last a day and name at most one Organization.

## Considered Options

- **Our own Workspace and membership tables in the Coordinator**: rejected. Clerk already has members, roles, invitations, an admin dashboard and a switch that turns Organization creation off.
- **Seal every Drive Key straight to every Member, with no Workspace Key**: rejected. Adding a Member would need one seal per Drive, and a Drive created later would need a seal per Member.

## Consequences

- The alpha release turns "Allow user-created organizations" off in Clerk, so the alpha is personal Workspaces only. Development builds turn it on.
- Clerk's free plan covers 100 retained Organizations with up to 20 members each.
- The Coordinator hands out public keys, and the alpha trusts it to hand out the right ones. A Coordinator that swapped in its own key could be given a Workspace Key.
- A Member added or removed in Clerk's dashboard takes effect without the app. Members added through the app join by an Invitation the Coordinator keeps (ADR-0022). Removal reaches a cache that missed the webhook within 5 minutes.
- Drives made before this decision, wrapped straight under the Master Key, are not migrated. None exists on mainnet.
