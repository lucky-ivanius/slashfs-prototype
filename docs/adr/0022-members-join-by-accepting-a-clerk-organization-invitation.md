# Members join by accepting a Clerk Organization invitation

An Admin invites an email address, and the person accepts or declines. Nobody joins a shared Workspace without consent, and the Coordinator answers an invitation the same whether or not an account has the email, so nobody can use it to find out who uses slashfs. This replaces adding a Member by looking their account up by email (ADR-0016).

Members join through Clerk's own invitation workflow, the way Clerk's components and dashboard do, and nothing makes them a Member at once. The Coordinator sends an Organization invitation through Clerk's Backend API, with the Admin who sent it in its private metadata, and Clerk emails it. The app lists the invitations Clerk matched to the account's email addresses, with only the Workspace's name, who sent it and the link to accept it at. Accept opens that link in the browser, as the email's link does, and Clerk's hosted pages sign the person in, or up, and make them a Member. The Coordinator never makes a Member itself. Decline revokes the invitation.

Clerk's `organizationMembership.created` webhook then lets the new Member reach the Workspace at once, and the Workspace records them as waiting for the Workspace Key. The first Admin's app to list the Drives seals the Workspace Key to its public key, and the Coordinator keeps that seal only if the Workspace is still at that generation and needs no new one, as apps already catch up on a new Drive Key Generation (ADR-0017). The app lists the Drives every 5 minutes, which is also how new invitations show.

## Considered Options

- **Invitations kept by the Coordinator, with no email**: rejected. They would show nowhere in Clerk's dashboard, and Clerk would stop being the one record of who may join a Workspace.
- **The Coordinator accepts for the app, by making the Member and revoking the invitation**: rejected. It steps around Clerk's workflow, and Clerk's dashboard would show accepted invitations as revoked.
- **Push a Live Sync message to the Admins' mounts when someone accepts**: not now. It reaches only an Admin with a Drive mounted, so the app would still need to list the Drives now and then.

## Consequences

- Every invitation is emailed by Clerk, with the Workspace's name, from the instance's sender. Clerk's "Organization invitation" email template must stay on. Shared Workspaces are off in the alpha (#14), and the email can be worded in Clerk's dashboard.
- An invitation stays good until it is revoked or expires, as in Clerk, even if the Admin who sent it is no longer one. One sent from Clerk's dashboard names no sender.
- Accepting happens in the browser, so the app lists the Drives every 10 seconds for a while after the user opens the link, until Clerk says they joined.
- The Clerk webhook endpoint must send `organizationMembership.created` too. Without it, a new Member waits up to 5 minutes, until the membership cache runs out.
- Clerk limits Organization invitations to 250 an hour per instance; past that, inviting answers `clerk_failed`.
- An Admin can invite anyone, as Clerk's defaults allow. Clerk makes no account when it sends an invitation, but a person with none who opens the link signs up, even while sign-up is invite-only, and joins the Workspace. So every Admin can bring new people into slashfs, whose own uploads the sponsor wallet then pays for. The Coordinator answers the same either way.
- While a removal waits for a new Workspace Key, no Workspace Key is sealed to a Member who joined. They get the new one, which the removed Member never had.
- An invitation names its sender by their email address when Clerk has no name for them. Only the person invited can read it.
