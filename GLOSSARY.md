# slashfs

slashfs (/fs) is a zero-disk virtual drive: files appear as a normal drive on the user's machine, while their encrypted contents live on 0G Storage and are only ever held locally in RAM.

## Workspaces, Drives and keys

**Workspace**:
A group of accounts that share Drives. Every account has a personal Workspace of its own, and can belong to shared Workspaces, where every Member can read and write every Drive.
_Avoid_: Team, organization (Clerk's name for a shared Workspace), account

**Member**:
An account that belongs to a Workspace.
_Avoid_: Collaborator, user, guest

**Drive**:
One mountable namespace of folders and files, with its own Drive Key and its own history. Each Drive belongs to one Workspace, which can hold several Drives.
_Avoid_: Volume, workspace, bucket

**Slug**:
A short lowercase handle for a Workspace, a Drive or an Agent, made from its name, by which it can be named instead of its ID. A Drive's or an Agent's Slug is unique within its Workspace, and a Workspace's among all Workspaces.
_Avoid_: Handle, alias, short name

**Master Key**:
The user's secret from which their account's key pair comes, and that opens their personal Workspace. It never leaves the user's devices.
_Avoid_: Account key, password

**Workspace Key**:
The secret that opens the Drive Keys of one Workspace's Drives, sealed to each Member's public key. Removing a Member replaces it with a new one that can open the ones before it.
_Avoid_: Team key, group key

**Drive Key**:
The secret that encrypts one Drive's content and metadata, kept wrapped under its Workspace Key, and sealed directly to each Agent that uses the Drive.
_Avoid_: File key, data key

**Drive Key Generation**:
One Drive Key in the sequence a Drive goes through. A new generation starts each time a Member or an Agent loses access to the Drive, and each generation can open the ones before it but not the ones after.
_Avoid_: Key version, epoch, rotation

**Recovery Key**:
The Master Key written out for the user to keep, shown as 24 words and as a code that both stand for the same key. Together with the user's sign-in, it brings their Drives back on a device that doesn't have the Master Key.
_Avoid_: Recovery Phrase, Recovery Kit, seed phrase, mnemonic, private key, backup code

**Device ID**:
A random ID a device makes for itself the first time it opens a Drive, so the Coordinator can count how many devices an account uses without learning anything about them. The user is reminded to copy their Recovery Key while only one device has opened their Drives.
_Avoid_: Holder ID, machine ID, device fingerprint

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

**Live Sync**:
Every mount of a Drive picking up each new Head within seconds, with no remount.
_Avoid_: Sync (on its own), refresh, push

**Pending**:
Data an app has saved that is not yet part of a Commit. It lives only in RAM and is lost if the client stops before committing it.
_Avoid_: Dirty, unsynced, cached

## Access

**Admin**:
A Member who can invite and remove a Workspace's Members and add and remove its Agents. An account is the Admin of its own personal Workspace.
_Avoid_: Owner, manager

**Invitation**:
An Admin's offer to an email address to join a shared Workspace. It shows only the Workspace's name and who sent it, and nobody joins until they accept it.
_Avoid_: Invite (as a noun), share, request

**Agent**:
A program rather than a person, such as an AI agent in a cloud sandbox, that an Admin sets up to use some of a Workspace's Drives, each read-only or read-write, with credentials of its own.
_Avoid_: Bot, service account, machine user

## Infrastructure

**Client**:
The slashfs program on a user's device that signs in, holds the Master Key, and mounts Drives. Each platform has its own Client.
_Avoid_: App (an app is any program that uses a Drive), front end, daemon

**Coordinator**:
The slashfs service that checks a user's sign-in, keeps each Drive's Head and wrapped keys, and pays for their 0G transactions, so users never hold a wallet. It never sees Drive content or keys.
_Avoid_: Relayer, backend, proxy, gas station

**Network**:
The 0G network a Client and its Coordinator use: testnet or mainnet. Accounts, Drives and Agents on one Network never appear on the other.
_Avoid_: Chain, environment, Galileo
