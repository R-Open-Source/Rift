#!/usr/bin/env bash
# Recreate the native bindings and platform libraries from the locked workspace.
set -euo pipefail
cd "$(dirname "$0")/.."
target="${CARGO_TARGET_DIR:-target}"
case "$(uname -s)" in
    Darwin) host=darwin-x86_64; library=librift_mobile.dylib ;;
    Linux) host=linux-x86_64; library=librift_mobile.so ;;
    *) echo "Use Linux or macOS for mobile builds" >&2; exit 1 ;;
esac
case "${1:-}" in
    android) platform=android; lang=kotlin ;;
    ios|simulator|device) platform=ios; lang=swift ;;
    *) echo "Usage: tools/mobile.sh android|ios|simulator|device" >&2; exit 1 ;;
esac
edition="${2:-${RIFT_EDITION:-offline}}"
features=(--no-default-features)
case "$edition" in
    online) features+=(--features online);;
    offline) ;;
    *) echo "Choose offline or online" >&2; exit 1 ;;
esac
generated="$PWD/apps/generated/$platform"
mkdir -p "$generated"
cargo build --locked -p rift-mobile --bin rift-bindgen --features bindings
cargo build --locked -p rift-mobile --lib "${features[@]}"
"$target/debug/rift-bindgen" generate --metadata-no-deps --language "$lang" --config crates/rift-mobile/uniffi.toml \
    --no-format --out-dir "$generated" "$target/debug/$library"

# Keep source paths on the build host out of distributed native libraries.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/src/Rift --remap-path-prefix=$target=/build/out"
if [[ "$platform" == android ]]; then
    sdk="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
    ndk="${ANDROID_NDK_HOME:-$sdk/ndk/29.0.14206865}"
    toolchain="$ndk/toolchains/llvm/prebuilt/$host/bin"
    export ANDROID_NDK_HOME="$ndk" ANDROID_NDK_ROOT="$ndk"
    for triple in ${RIFT_ANDROID_TARGETS:-aarch64-linux-android}; do
        case "$triple" in
            aarch64-linux-android) abi=arm64-v8a ;;
            x86_64-linux-android) abi=x86_64 ;;
            *) echo "Unsupported Android target $triple" >&2; exit 1 ;;
        esac
        prefix="$toolchain/${triple}28"
        test -x "$prefix-clang" || { echo "Check ANDROID_NDK_HOME" >&2; exit 1; }
        cargo_target=$(echo "$triple" | tr '[:lower:]-' '[:upper:]_')
        env "AR_${triple//-/_}=$toolchain/llvm-ar" "CC_${triple//-/_}=$prefix-clang" \
            "CXX_${triple//-/_}=$prefix-clang++" "CARGO_TARGET_${cargo_target}_LINKER=$prefix-clang" \
            cargo build --locked -p rift-mobile --lib "${features[@]}" --release --target "$triple"
        mkdir -p "$generated/jniLibs/$abi"
        cp "$target/$triple/release/librift_mobile.so" "$generated/jniLibs/$abi/"
        "$toolchain/llvm-strip" --strip-debug "$generated/jniLibs/$abi/librift_mobile.so"
    done
    mkdir -p "$generated/assets" "$generated/res/drawable-nodpi"
    printf '%s\n' "$edition" > "$generated/assets/rift-edition"
    cp crates/rift-app/icons/rift.png "$generated/res/drawable-nodpi/rift.png"
else
    [[ "$(uname -s)" == Darwin ]] || { echo "iOS requires Xcode on macOS" >&2; exit 1; }
    # Keep Rust and its C/assembly dependencies on the same deployment
    # target as the Swift app even when building with a newer SDK.
    export IPHONEOS_DEPLOYMENT_TARGET=17.0
    mkdir -p "$generated/Assets.xcassets"
    cp -R apps/ios/Rift/Assets.xcassets/. "$generated/Assets.xcassets/"
    cp assets/rift-icon.png "$generated/Assets.xcassets/AppIcon.appiconset/Rift.png"
    version=$(awk -F'"' '/^version = /{print $2;exit}' Cargo.toml)
    number=$(echo "$version" | awk -F. '{print $1*1000000+$2*1000+$3}')
    printf 'MARKETING_VERSION = %s\nCURRENT_PROJECT_VERSION = %s\n' "$version" "$number" > "$generated/Version.xcconfig"
    if [[ "$edition" == online ]]; then
        echo 'SWIFT_ACTIVE_COMPILATION_CONDITIONS = $(inherited) RIFT_ONLINE' >> "$generated/Version.xcconfig"
        echo 'INFOPLIST_KEY_NSCameraUsageDescription = 使用相机扫描管理员提供的 Reign 服务器二维码。' >> "$generated/Version.xcconfig"
    fi
    sim=aarch64-apple-ios-sim
    if [[ "$(uname -m)" == x86_64 ]]; then sim=x86_64-apple-ios; fi
    case "$1" in
        ios) triples=("$sim" aarch64-apple-ios) ;;
        device) triples=(aarch64-apple-ios) ;;
        simulator) triples=("$sim") ;;
    esac
    for triple in "${triples[@]}"; do
        dest=iphoneos
        if [[ "$triple" == "$sim" ]]; then dest=iphonesimulator; fi
        cargo build --locked -p rift-mobile --lib "${features[@]}" --release --target "$triple"
        mkdir -p "$generated/$dest"
        cp "$target/$triple/release/librift_mobile.a" "$generated/$dest/"
    done
fi
