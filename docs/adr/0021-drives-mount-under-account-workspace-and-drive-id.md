# Drives mount under their account, Workspace and Drive ID, and the personal Drive keeps a shared name

A Drive mounts at `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>`. The account is the Clerk user ID of the person who mounts it, or `agent_` and the Agent ID in hex for an Agent. The Workspace ID is the Clerk user ID for the personal Workspace, and the Clerk Organization ID for a shared one. The Drive ID is in lowercase hex. For example, `~/slashfs/user_2x/workspaces/user_2x/9f3a…` is a personal Drive, and `~/slashfs/user_2x/workspaces/org_7k/41c0…` is a Drive of a shared Workspace. This replaces the `~/slashfs/<Drive name>` of ADR-0008.

A Drive name is unique only among the Drives of the Member who makes it. Once shared Workspaces exist (ADR-0016), two of one account's Drives can have the same name: a personal "Docs" and a "Docs" another Member made in a shared Workspace. Both used to mount at `~/slashfs/Docs`, and the second mount failed. Each Drive ID is unique, so the new folders never clash. Neither do two accounts that sign in on one Mac.

When a command finds a Drive by name, as `slashfs mount <Drive>` does, the Drive in the personal Workspace has the name. Without one there, a name in two or more shared Workspaces is refused until `--workspace` names one, by its ID or its name.

The Client checks that the account and Workspace IDs are plain folder names (ASCII letters, digits and `_`, 1 to 64 of them) before it mounts, because they come from the Coordinator and must not climb out of `~/slashfs`.

## Considered Options

- **Keep `~/slashfs/<Drive name>`, and add the Workspace name only when two names clash**: rejected. A Drive's folder would move when another Member adds a Drive of the same name, and everything that knew the old folder would break.
- **`~/slashfs/<Workspace name>/<Drive name>`**: rejected. A personal Drive called "Acme" clashes with the folder of a Workspace called "Acme", and two Workspaces can have one name.
- **Refuse a Drive name another Member already uses**: rejected. A Member can't see the personal Drives of the others, and a Member added later can bring a clash with them.

## Consequences

- No Drive name is written to disk as a folder name, which suits SPEC §10's rule that Drive names are only stored sealed.
- The folders don't say which Drive they hold. People open a Drive through "Open in Finder" in the menu, and the CLI prints where it mounted. Finder may show the Drive ID as the mount's name.
- Scripts and Agents that used `~/slashfs/<Drive name>` must use the new folder, or pass a mountpoint to `slashfs mount`.
- Empty folders that older builds made under `~/slashfs/<Drive name>` stay until someone deletes them. A mount a crash left there is still cleared at the next start.
