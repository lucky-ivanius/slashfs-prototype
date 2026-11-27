# Members join by accepting a Clerk Organization invitation

An Admin invites an email address, and the person accepts or declines. Nobody joins a shared Workspace without consent, and the Coordinator answers an invitation the same whether or not an account has the email, so nobody can use it to find out who uses slashfs. This replaces adding a Member by looking their account up by email (ADR-0016).

Clerk keeps the invitations, as its own Organization invitations, the way Clerk's components and dashboard do. The Coordinator sends one through Clerk's Backend API, with the Admin who sent it in its private metadata, and Clerk emails it. The app lists the invitations Clerk matched to the account's email addresses, with only the Workspace's name and who sent it. The macOS app signs in with OAuth, which can't use Clerk's Frontend API to accept, so the Coordinator accepts for it: it makes the account an `org:member` and revokes the invitation. Accepting through the link in Clerk's email works too.

Either way, the Workspace then records the account as waiting for the Workspace Key. The first Admin's app to list the Drives seals the Workspace Key to its public key, and the Coordinator keeps that seal only if the Workspace is still at that generation and needs no new one, as apps already catch up on a new Drive Key Generation (ADR-0017). The app lists the Drives every 5 minutes, which is also how new invitations show.

## Considered Options

- **Invitations kept by the Coordinator, with no email**: rejected. They would show nowhere in Clerk's dashboard, and Clerk would stop being the one record of who may join a Workspace.
- **Push a Live Sync message to the Admins' mounts when someone accepts**: not now. It reaches only an Admin with a Drive mounted, so the app would still need to list the Drives now and then.

## Consequences

- Every invitation is emailed by Clerk, with the Workspace's name, from the instance's sender. Clerk's "Organization invitation" email template must stay on. Shared Workspaces are off in the alpha (#14), and the email can be worded in Clerk's dashboard.
- An invitation counts only while the Admin who sent it is still an Admin. One sent from Clerk's dashboard names no sender.
- The Coordinator accepts by revoking the invitation, so Clerk's dashboard shows an accepted one as revoked.
- Clerk limits Organization invitations to 250 an hour per instance; past that, inviting answers `clerk_failed`.
- Clerk lets anyone with an Organization invitation sign up, even while sign-up is invite-only, and makes the account if none exists. So the Coordinator sends an invitation only to an address that already has an account, and answers the same for one that has none. An Admin can't bring new people into slashfs, and someone who signs up later must be invited again.
- An invitation to an address with no account costs one Clerk call fewer, so its answer can come a little sooner. That timing is all it gives away.
- While a removal waits for a new Workspace Key, no Workspace Key is sealed to a Member who joined. They get the new one, which the removed Member never had.
- An invitation names its sender by their email address when Clerk has no name for them. Only the person invited can read it.
