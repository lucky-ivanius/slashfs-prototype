#!/bin/zsh
# Builds LaunchdSpike.app, signs it ad hoc and installs it at ~/Applications.
# Usage: ./build.sh
set -euo pipefail
cd "${0:A:h}"

app=build/LaunchdSpike.app
rm -rf build
mkdir -p "$app/Contents/MacOS" "$app/Contents/Library/LaunchAgents"
swiftc -O -swift-version 6 -parse-as-library -target arm64-apple-macos14 \
	Sources/main.swift -o "$app/Contents/MacOS/LaunchdSpike"
cp Resources/Info.plist "$app/Contents/Info.plist"
cargo build --release --quiet --manifest-path tls-probe/Cargo.toml
cp tls-probe/target/release/tls-probe "$app/Contents/MacOS/tls-probe"
codesign --force --sign - --options runtime "$app/Contents/MacOS/tls-probe"
cp Resources/com.slashfs.spike.launchd.plist "$app/Contents/Library/LaunchAgents/"
codesign --force --sign - --options runtime --identifier com.slashfs.spike.launchd \
	--entitlements Resources/LaunchdSpike.entitlements "$app"

mkdir -p ~/Applications
install=${SPIKE_APP:-$HOME/Applications/LaunchdSpike.app}
rm -rf "$install"
ditto "$app" "$install"
# Without this, SMAppService pins the job to a stale cdhash from an earlier ad hoc build and
# launchd refuses to start it (Launch Constraint Violation). See README "Ad hoc signing".
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$install"
# The probe's legacy keychain item trusts only the build that made it. A new ad hoc signature
# would raise a SecurityAgent prompt at launch and block the main thread, so start afresh.
security delete-generic-password -s com.slashfs.spike.launchd -a probe >/dev/null 2>&1 || true
echo "installed $install"
