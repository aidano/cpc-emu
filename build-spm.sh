#!/bin/sh
# Regenerates the CpcEmu Swift package: UniFFI bindings plus the
# cpc_emuFFI.xcframework (static library slices) built from this crate.
#
# The package is a plain directory ("CpcEmu/") that an Xcode project consumes
# as a local path dependency. Run this once after cloning, and whenever the
# Rust core or the FFI surface changes.
#
# Platform notes:
#   - macos@10_15 keeps a macOS arm64 slice in the framework so the bridge can
#     be smoke-tested from a plain SwiftPM executable on the host Mac.
#   - The x86_64 halves are excluded: Apple Silicon never runs Intel simulator
#     slices, and the macOS slice stays arm64-only.
set -eu
cd "$(dirname "$0")"

cargo swift package \
    -p macos@10_15 \
    -p ios@13 \
    -n CpcEmu \
    -r \
    -F ffi \
    --no-default-features \
    --exclude-arch x86_64-apple-darwin \
    --exclude-arch x86_64-apple-ios-sim \
    -y

# cargo-swift leaves its uniffi-bindgen scratch directory behind.
rm -rf generated

# Bundle the firmware images the app auto-boots/auto-fits with. They live in
# the repo's roms/ directory; the Resources dir is gitignored and recreated
# here. Missing images are a warning, not an error: the app falls back to
# its pickers.
mkdir -p ios/CpcApp/Resources
for rom in amsdos cpc6128; do
    if [ -f "roms/$rom.rom" ]; then
        cp "roms/$rom.rom" ios/CpcApp/Resources/
    else
        echo "warning: roms/$rom.rom not found; the app will not bundle it"
    fi
done

echo "CpcEmu package regenerated: CpcEmu/Package.swift + CpcEmu/cpc_emuFFI.xcframework"
