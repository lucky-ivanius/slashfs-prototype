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
cp Resources/com.slashfs.spike.launchd.plist "$app/Contents/Library/LaunchAgents/"
codesign --force --sign - --options runtime --identifier com.slashfs.spike.launchd "$app"

mkdir -p ~/Applications
install=${SPIKE_APP:-$HOME/Applications/LaunchdSpike.app}
rm -rf "$install"
ditto "$app" "$install"
echo "installed $install"
