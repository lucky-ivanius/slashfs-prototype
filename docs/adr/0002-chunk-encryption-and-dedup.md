# Chunks use XChaCha20-Poly1305 with keyed-BLAKE3 Chunk IDs, not the 0G SDK's AES-256-CTR

Each Chunk is encrypted on its own with XChaCha20-Poly1305 under the Drive Key, using a fresh random nonce. Its Chunk ID is BLAKE3 of the plaintext, keyed with a key derived from the Drive Key, and the Manifest uses the Chunk ID to deduplicate within one Drive. We do not use the 0G SDK's built-in encryption, even though it's the obvious choice: AES-256-CTR is unauthenticated, so a tampered Chunk would decrypt to garbage without any error.

## Considered Options

- **0G SDK AES-256-CTR**: rejected because it provides no integrity check on decryption.
- **Convergent encryption** (key derived from content): rejected. It would deduplicate across Drives, but it reveals whether two Drives hold the same file.

## Consequences

Deduplication only works within a single Drive. Re-encrypting a Chunk produces different ciphertext, so the Chunk ID, not the 0G root, is what detects that two Chunks are the same.
