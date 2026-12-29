#!/usr/bin/env bash
# Package and verify a local release. Credentials never enter Gradle or CI.
set -euo pipefail
cd "$(dirname "$0")/.."
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
tools="$ANDROID_HOME/build-tools/35.0.0"
signer="$HOME/Library/Application Support/Rift/Signing/Android/RiftAndroidSigner"
[[ "$(uname -s)" == Darwin && -x "$signer" && -z "${CI:-}" ]] || { echo "请在保管发行签名的 Mac 上运行" >&2; exit 1; }
version=$(awk -F'"' '/^version = /{print $2;exit}' Cargo.toml)
unsigned=apps/android/app/build/outputs/apk/release/app-release-unsigned.apk
edition=$(unzip -p "$unsigned" assets/rift-edition)
case "$edition" in
    offline) label=Offline ;;
    online) label=Online ;;
    *) echo "无法确认 Android 发行版本" >&2;exit 1 ;;
esac
[[ "$edition" == "$(cat apps/generated/android/assets/rift-edition)" && "$edition" == "${1:-$edition}" ]] || { echo "Android 发行版本不符" >&2; exit 1; }
release="${CARGO_TARGET_DIR:-target}/release/updates/Rift-$version-$label-android-arm64.apk"
[[ ! -e "$release" ]] || { echo "同版本文件已存在，请先核对保留版本" >&2; exit 1; }
info=$("$tools/aapt2" dump badging "$unsigned")
grep -F "name='org.ropensource.rift'" <<< "$info" | grep -F "versionName='$version'" >/dev/null
grep -Fx "native-code: 'arm64-v8a'" <<< "$info" >/dev/null
if grep -q '^application-debuggable' <<< "$info"; then echo "不能发布调试包" >&2; exit 1; fi
"$tools/zipalign" -c -P 16 4 "$unsigned"
mkdir -p "$(dirname "$release")"
stage=$(mktemp -d "$(dirname "$release")/.apk.XXXXXXXX")
trap 'if [[ -f "$stage/signed.apk" ]]; then unlink "$stage/signed.apk"; fi; rmdir "$stage"' EXIT
"$signer" --sign "$unsigned" "$stage/signed.apk"
"$tools/zipalign" -c -P 16 4 "$stage/signed.apk"
cert=$("$tools/apksigner" verify --print-certs "$stage/signed.apk" | awk '/certificate SHA-256 digest:/ {print $NF}')
[[ "$cert" == "$(cat apps/android/release-cert.sha256)" ]] || { echo "签名证书不一致" >&2; exit 1; }
mv "$stage/signed.apk" "$release"
shasum -a 256 "$release"
