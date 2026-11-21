# An Agent token carries a Clerk API key and the Agent's private key

An Admin creates an Agent in the app, choosing the Workspace's Drives it may use, each read-only or read-write. The Admin's Mac makes the Agent's X25519 key pair and seals each chosen Drive Key to it with HPKE. The Coordinator creates a Clerk API key whose subject is the Workspace's Organization, or the account for a personal Workspace, with a claim naming the Agent. The app shows the **Agent token** once: a versioned string holding the API key and the Agent's private key. A sandbox gives it to the Linux CLI as `SLASHFS_AGENT_TOKEN`, and the CLI keeps it in RAM only.

The Coordinator accepts only API keys that carry its Agent claim, because Clerk lets users create their own API keys through its Frontend API. It moves the Head only for read-write Agents. Tokens don't expire. Removing an Agent revokes its API key, which Clerk applies at once, and starts a new Drive Key Generation for each of its Drives (ADR-0017).

## Considered Options

- **Approve each sandbox from a Mac with a code**: rejected. Sandboxes start and stop all day, and nobody is there to approve them.
- **Sign the Agent in as the person who made it**: rejected. The Master Key would sit in a sandbox, and a leak would open every Drive the person can reach.
- **Clerk M2M tokens**: rejected. They are for services the developer configures, not credentials that end users make for themselves.
- **Tokens that expire**: rejected for the alpha. A short lifetime can't take back key material the Agent already holds.

## Consequences

- A leaked token opens the Agent's Drives until the Agent is removed. The app shows when each Agent last connected.
- Read-only is enforced for writing only. A read-only Agent holds the Drive Key and can read everything in the Drive.
- Clerk's free tier covers 1,000 API key creations and 100,000 verifications a month. The Coordinator caches a verified key for up to 5 minutes, and removing an Agent clears its cache entry.
