#!/bin/sh

app_id="com.rustystreams.RustyStreams.Devel"
cwd="flatpak"

# Generate cargo dependencies sources list for offline flatpak builds
# (requires https://github.com/flatpak/flatpak-builder-tools checked out separately)
python3 "${FLATPAK_CARGO_GENERATOR:-flatpak-cargo-generator.py}" Cargo.lock -o "$cwd/cargo-sources.json"

# Build the flatpak
flatpak-builder --repo=$cwd/repo --force-clean $cwd/build $cwd/$app_id.json

# Create the flatpak bundle
flatpak build-bundle $cwd/repo $cwd/$app_id.flatpak $app_id
