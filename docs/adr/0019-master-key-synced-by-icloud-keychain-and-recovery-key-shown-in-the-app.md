# The Master Key syncs through iCloud Keychain, and the Recovery Key is shown in the app

Onboarding no longer shows a phrase. First launch is three steps: sign in, name your first Drive, and the Drive opens in Finder. The app creates the Master Key and keeps it in the Keychain as a synchronizable item, so every Mac on the user's Apple Account has it after signing in. Apple can't read synced Keychain items.

The Master Key can also be written out as the **Recovery Key**. "Show Recovery Key" in Settings shows it as 24 BIP39 words and as a code, which both stand for the same 256 bits, each with a Copy button. The app reminds the user while their account has opened Drives on only one Mac and they haven't copied the Recovery Key. On a Mac whose Keychain doesn't have the Master Key, the app asks for the Recovery Key, in either form. It checks the key by opening the personal Workspace Key before storing anything.

## Considered Options

- **Keep the 24 words and the 3-word quiz in onboarding**: rejected. Most users never need the words, and the step is where they give up.
- **Approve a new Mac from one that has the key, with a code**: deferred. iCloud Keychain and the Recovery Key cover the alpha.
- **Passkeys with the WebAuthn PRF extension**: deferred. They need macOS 15, an associated domain, and more than one passkey so that deleting one doesn't lose the data.
- **Keep the Master Key only in 1Password**: rejected. The app would need 1Password unlocked at every launch, and mounting at login would break.
- **Save the Recovery Key as a file**: dropped for now. Copying the words or the code covers it.

## Consequences

- Trust moves to the Apple Account. Whoever controls it and a device passcode can get the Master Key.
- Deleting a synced item deletes it on every Mac, so "Remove This Mac…" goes. Sign Out stays, and giving a Mac away means erasing it.
- Syncing needs the data protection keychain under the app's access group, and so a provisioning profile. Debug builds signed ad hoc keep the login keychain, which doesn't sync, so a second Mac on a Debug build uses the Recovery Key. A spike on two Macs with a Developer ID build confirms sync before release.
- The Recovery Key alone opens nothing. The wrapped keys come only from the Coordinator, to the signed-in account.
