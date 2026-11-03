# Namespace is immutable Manifests on 0G plus a Head in a Cloudflare Durable Object, not 0G KV

`SPEC.md` puts the namespace in 0G KV. We store each Drive's Manifest as encrypted data on 0G's log layer instead, and keep only the Head (Drive ID → latest Manifest location) in a Cloudflare Durable Object. A Commit moves the Head only if it still points at the Manifest the writer started from. Reading 0G KV needs a `zgs_kv` node, and 0G runs none publicly. A node only serves the streams in its config, needs persistent disk (so it can't run on Cloudflare), and either holds our decryption key or serves ciphertext to anyone. Its write-to-read lag is undocumented. 0G's own drive app dropped KV for manifest files for the same reasons ([0g-drive D3](https://github.com/0gfoundation/0g-drive/blob/main/docs/decisions.md)).

## Consequences

- The Head is a central pointer that we operate. The content it points to can still be verified by its Merkle root.
- Manifest uploads carry a tag with the random Drive ID, so a lost Head can be rebuilt from the chain.
- Every old Manifest stays valid, which gives versions and forks for free.
- Writing to the Durable Object is how we stop two writers from silently overwriting each other's Commits; this check happens before any gas is spent.
