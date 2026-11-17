# slashfs

slashfs (/fs) is a zero-disk virtual drive: files appear as a normal drive on the user's machine, while their encrypted contents live on 0G Storage and are only ever held locally in RAM.

## Drives and keys

**Drive**:
One mountable namespace of folders and files, with its own Drive Key and its own history. An account can own several Drives.
_Avoid_: Volume, workspace, bucket

**Master Key**:
The user's secret that unlocks all of their Drive Keys. It never leaves the user's devices.
_Avoid_: Account key, password

**Drive Key**:
The secret that encrypts one Drive's content and metadata, kept wrapped under the Master Key.
_Avoid_: File key, data key

**Recovery Phrase**:
The Master Key written as 24 words, shown to the user once. It is the only way to get the Master Key onto a new device.
_Avoid_: Seed phrase, mnemonic, backup code

## Content

**Chunk**:
A variable-size piece of a file's content, cut at content-defined boundaries and encrypted on its own.
_Avoid_: Block, segment (a Segment is 0G's fixed 256 KiB unit, a different thing)

**Chunk ID**:
The identifier of a Chunk, derived from its plaintext and the Drive Key. Identical Chunks within one Drive share a Chunk ID; identical Chunks in different Drives do not.
_Avoid_: Chunk hash, chunk root

**Manifest**:
The complete description of a Drive at one point in time: its folder tree, file metadata, and the ordered Chunks that make up each file.
_Avoid_: Index, metadata, snapshot

**Pack**:
One upload to 0G that carries many Chunks at once. Each Chunk is located by its Pack and its position inside it.
_Avoid_: Bundle, batch, blob

## History and sync

**Commit**:
The act of making new content part of a Drive's history: uploading the Pack and Manifest that describe it, then moving the Head to that Manifest.
_Avoid_: Save, flush, sync

**Head**:
The pointer to a Drive's latest Manifest. Moving the Head is what makes a Commit visible to other devices.
_Avoid_: Root, tip, latest

**Writer Lease**:
The right to Commit to a Drive, held by one device at a time. Other devices can mount the Drive, but only read it.
_Avoid_: Lock, writer token

**Pending**:
Data an app has saved that is not yet part of a Commit. It lives only in RAM and is lost if the client stops before committing it.
_Avoid_: Dirty, unsynced, cached

## Programs

**App**:
The graphical slashfs program for one platform, such as the macOS App. It is how most users set up and use their Drives.
_Avoid_: GUI, frontend, desktop client

**CLI**:
The `slashfs` command, for development and advanced users. It can do everything the App does, and more.
_Avoid_: Binary, tool

## Infrastructure

**Relayer**:
The slashfs service that checks a user's sign-in and quota and pays for their 0G transactions, so users never hold a wallet. It never sees Drive content or keys.
_Avoid_: Backend, proxy, gas station
