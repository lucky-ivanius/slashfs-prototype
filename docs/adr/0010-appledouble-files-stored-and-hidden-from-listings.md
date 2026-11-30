# AppleDouble files are stored as files and hidden from listings

NFSv3 has no extended attributes, so the macOS client keeps a file's attributes, Finder tags among them, in a `._<name>` AppleDouble file beside it. A Drive stores these like any other file, so the attributes survive a remount. A folder listing leaves out each `._<name>` whose `<name>` is in the same folder, so `ls`, Finder and `git` see what a local disk shows. Without this, a `git clone` into a Drive lists about 1,500 untracked `._` files (issue #10). An orphaned `._` file, whose `<name>` is gone, stays listed. macOS opens every `._` file by name, so hiding them changes only what a listing shows (SPEC §5.5).

## Considered Options

- **List every `._` file**: rejected. Every `git clone` shows untracked files, and Finder shows a second file for nearly every file.
- **Hide every `._` file**: rejected. Before macOS removes a folder it lists it and removes the orphaned `._` files it finds. If those were hidden too, removing the folder would fail with "Directory not empty".
- **Stop macOS writing `._` files**: rejected. The macOS NFSv3 client has no option for it, and without the files Finder tags have nowhere to go.
- **Store extended attributes natively**: deferred. It needs NFSv4 named attributes (`mount_nfs -o namedattr`), SMB or FSKit. `nfsserve` supports only NFSv3, and ADR-0001 rejects SMB and defers FSKit. FSKit is where this decision goes away (see Consequences).

## Consequences

- The rule matches by name only. A real file named `._foo` beside `foo`, such as one a repo committed by mistake, is hidden from listings while `foo` exists. It still opens by name, and `git` still finds it when it tracks it.
- Renaming a folder over one that holds only orphaned `._` files fails with "Directory not empty", because macOS cleans up orphans only when it removes a folder. The orphans are listed, so the user can delete them.
- A Drive written from a Mac holds a `._` file for nearly every file, so its Manifests hold about twice as many entries. The files are small and packed together, so they add little to what 0G costs.
- The rule lives in `slashfs-core` (`view::without_attached_appledouble`). It moved there from `slashfs-nfs` when the Linux FUSE mount (#85, ADR-0023) became a second reader that has to show the same listing, so a Drive written from a Mac lists the same in an Agent's sandbox.
- An FSKit `MountAdapter` would store extended attributes natively, so macOS would write no `._` files and the rule would not be needed. Moving to it means turning the `._` files already in Drives into attributes, or keeping this rule for them.
