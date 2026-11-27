# Members join by an Invitation the Coordinator keeps, not Clerk's

An Admin invites an email address, and the person accepts or declines in the app. Nobody joins a shared Workspace without consent, and the Coordinator answers an Invitation the same whether or not an account has the email, so nobody can use it to find out who uses slashfs. This replaces adding a Member by looking their account up by email (ADR-0016).

The Coordinator keeps each Invitation in a Durable Object per lowercase email address, with only the Workspace's name, who sent it and when. An account sees the Invitations sent to the email addresses Clerk has verified for it. Accepting makes it an `org:member` of the Clerk Organization, so Clerk still says who is a Member. The Workspace then records the account as waiting for the Workspace Key. The first Admin's app to list the Drives seals the Workspace Key to its public key, and the Coordinator keeps that seal only if the Workspace is still at that generation, as apps already catch up on a new Drive Key Generation (ADR-0017). The app lists the Drives every 5 minutes, which is also how new Invitations show.

## Considered Options

- **Clerk's Organization invitations**: rejected. Creating one always sends Clerk's email, with a link to Clerk's Account Portal, where accepting skips the app. Clerk's Backend API has no way to accept one for a user. It also allows 250 an hour per instance, and would email a stranger whatever Workspace name an Admin chose.
- **Push a Live Sync message to the Admins' mounts when someone accepts**: not now. It reaches only an Admin with a Drive mounted, so the app would still need to list the Drives now and then.

## Consequences

- An Invitation to an email with no account waits unseen. Restricted sign-up means nobody can sign up with it unless they are on the invite list.
- A Member added in Clerk's dashboard also waits for the Workspace Key, and gets it once they list their Workspaces and an Admin's app lists the Drives.
- Until an Admin's app runs, a Member who accepted reaches nothing: the Coordinator gives them no Workspace Key to open the Drives.
- Each address keeps at most 100 Invitations, so an Admin can't fill a Durable Object without limit.
- An Invitation counts only while its sender is still an Admin, so removing an Admin also ends the Invitations they sent.
- While a removal waits for a new Workspace Key, no Workspace Key is sealed to a Member who joined. They get the new one, which the removed Member never had.
- An Invitation names its sender by their email address when Clerk has no name for them. Only the person invited can read it.
