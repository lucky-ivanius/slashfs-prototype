# Live Sync pushes Heads over the Drive's Durable Object WebSockets, and a mount asks for the Head again after each Commit

Every mount keeps a WebSocket to its Drive's Durable Object (`GET /v1/drives/<id>/live`). The object sends `current`, the Head now, first, then `head` on every move, and `current` again whenever the mount sends `ask`. The sockets hibernate, so an idle Drive costs nothing, and Cloudflare answers the mount's pings without waking the object.

The object sends each socket its messages in the order the Head moved. The only thing out of that order is a mount's own Commit: its compare-and-swap answer comes back over HTTP, and a `head` sent just before the swap can arrive after it. So once a Commit ends, the mount ignores `head` until it hears `current`, and asks with `ask`. Everything after that answer is newer than its own Commit. The mount counts the answers still to come, so an answer to an ask made before its latest Commit ended, or the greeting of a connection opened before then, doesn't count as that answer.

A mount follows a Head by switching every path it has nothing Pending for to the new Head, matching nodes by name so open files keep their node numbers. A path counts as unchanged when it is the same node as the folder's last followed version lists. The followed Head then becomes the mount's base, so its next Commit is made from it and needs no merge unless the Head moves again.

## Considered Options

- **Poll the Head**: rejected. Seconds of lag cost a request per mount every few seconds, and the Durable Object would wake for each.
- **A version number on every Head move**: rejected for now. It would order the mount's own Commit without the `ask` round trip, but changes the Head-moving API the merge relies on.
- **Remount, or swap the whole tree, on each move**: rejected. Finder would lose open windows and files, and Pending changes would have to be carried over by hand.
- **Keep the old base and follow for display only**: rejected. A file switched to the other writer's version and then saved back to its old content would merge as unchanged and lose the save.

## Consequences

- A mount that Commits non-stop, such as one copying a large folder, catches up with other writers when it pauses, since moves during a Commit wait for the next `current`.
- No Commit starts while a Head is being followed, which takes the fetches of the changed folder nodes; a follow that can't fetch them in time changes nothing and asks again.
- A folder a mount deleted comes back, as the merge has it, with only what another writer added to it meanwhile.
- Each socket is tagged with the Member's user ID, so a later removal can close their sockets.
- The macOS mount uses `actimeo=1`, because the NFS client would otherwise trust its attribute cache for up to a minute.
