#!/usr/bin/env bash
# Builds the phone apps into mobile/dist:
#
#   build.sh android      dumbot-android.apk (arm64-v8a and x86_64), signed
#   build.sh ios          dumbot-ios.ipa (devices; signed when IOS_SIGN_IDENTITY is set)
#   build.sh ios-sim      dumbot-ios-simulator.app.zip (the iOS simulator on Apple silicon)
#
# Android needs ANDROID_HOME (platform, build-tools and an NDK), kotlinc and a JDK. It's signed
# with ANDROID_KEYSTORE (and ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS) when set, otherwise
# with a debug key. iOS needs Xcode; IOS_SIGN_IDENTITY and IOS_PROVISIONING_PROFILE sign it.
# DEBUG=1 builds without optimizations.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
DIST="$HERE/dist"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
PROFILE=release
CARGO_PROFILE=(--release)
if [ "${DEBUG:-}" = 1 ]; then
  PROFILE=debug
  CARGO_PROFILE=()
fi
mkdir -p "$DIST"

# The Rune checkout cargo uses, for its Android host (Kotlin) sources.
rune_dir() {
  cargo metadata --manifest-path "$HERE/Cargo.toml" --format-version 1 \
    | python3 -c 'import json,sys,os; m=json.load(sys.stdin); print(os.path.dirname(next(p["manifest_path"] for p in m["packages"] if p["name"]=="rune")))'
}

android() {
  local sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  [ -d "$sdk" ] || { echo "set ANDROID_HOME" >&2; exit 1; }
  local ndk="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:-}}"
  [ -n "$ndk" ] || ndk="$(ls -1d "$sdk"/ndk/* 2>/dev/null | sort -V | tail -n 1)"
  [ -d "$ndk" ] || { echo "no Android NDK (set ANDROID_NDK_HOME)" >&2; exit 1; }
  local platform tools jar host
  platform="$(ls -1d "$sdk"/platforms/android-* | sort -V | tail -n 1)"
  tools="$(ls -1d "$sdk"/build-tools/* | sort -V | tail -n 1)"
  jar="$platform/android.jar"
  case "$(uname -s)" in
    Darwin) host=darwin-x86_64 ;;
    *) host=linux-x86_64 ;;
  esac
  local bin="$ndk/toolchains/llvm/prebuilt/$host/bin"
  local out="$HERE/target/android"
  rm -rf "$out"
  mkdir -p "$out/apk" "$out/dex" "$out/res/mipmap"

  for abi in arm64-v8a x86_64; do
    local target
    case "$abi" in
      arm64-v8a) target=aarch64-linux-android ;;
      x86_64) target=x86_64-linux-android ;;
    esac
    local env="${target//-/_}" upper cc
    upper="$(printf '%s' "$env" | tr '[:lower:]' '[:upper:]')"
    cc="$bin/${target}26-clang"
    echo "Building libdumbot_mobile.so ($abi)..."
    env "CC_$env=$cc" "AR_$env=$bin/llvm-ar" "CARGO_TARGET_${upper}_LINKER=$cc" \
      cargo build --manifest-path "$HERE/Cargo.toml" --lib --target "$target" "${CARGO_PROFILE[@]}"
    mkdir -p "$out/apk/lib/$abi"
    cp "$HERE/target/$target/$PROFILE/libdumbot_mobile.so" "$out/apk/lib/$abi/"
  done

  echo "Compiling the Rune Android host..."
  local rune kotlin_home stdlib
  rune="$(rune_dir)"
  kotlinc -cp "$jar" -jvm-target 11 -d "$out/classes.jar" "$rune"/android/src/main/java/dev/rune/*.kt 2>&1 \
    | grep -v '^warning:' || true
  [ -f "$out/classes.jar" ] || { echo "kotlinc failed" >&2; exit 1; }
  kotlin_home="$(cd "$(dirname "$(realpath "$(command -v kotlinc)")")/.." && pwd)"
  stdlib="$(ls "$kotlin_home"/lib/kotlin-stdlib.jar "$kotlin_home"/libexec/lib/kotlin-stdlib.jar 2>/dev/null | head -1 || true)"
  # d8 warns about every class when kotlinc is newer than it; only show its output on failure.
  "$tools/d8" --lib "$jar" --min-api 26 --output "$out/dex" "$out/classes.jar" ${stdlib:+"$stdlib"} \
    > "$out/d8.log" 2>&1 || { cat "$out/d8.log" >&2; exit 1; }

  echo "Packaging..."
  sips -z 192 192 "$ROOT/assets/icon.png" --out "$out/res/mipmap/ic_launcher.png" >/dev/null 2>&1 \
    || cp "$ROOT/assets/icon.png" "$out/res/mipmap/ic_launcher.png"
  "$tools/aapt2" compile --dir "$out/res" -o "$out/res.zip"
  local code
  code="$(echo "$VERSION" | awk -F. '{ print $1 * 10000 + $2 * 100 + $3 }')"
  sed -e "s/@VERSION@/$VERSION/" -e "s/@VERSION_CODE@/$code/" "$HERE/android/AndroidManifest.xml" > "$out/AndroidManifest.xml"
  "$tools/aapt2" link -I "$jar" --manifest "$out/AndroidManifest.xml" -o "$out/unaligned.apk" "$out/res.zip"
  cp "$out/dex/classes.dex" "$out/apk/"
  (cd "$out/apk" && zip -q -r "$out/unaligned.apk" classes.dex lib)
  "$tools/zipalign" -f -p 4 "$out/unaligned.apk" "$out/aligned.apk"

  local ks="${ANDROID_KEYSTORE:-}" pass="${ANDROID_KEYSTORE_PASSWORD:-android}" alias="${ANDROID_KEY_ALIAS:-androiddebugkey}"
  if [ -z "$ks" ]; then
    ks="$HERE/target/debug.keystore"
    [ -f "$ks" ] || keytool -genkeypair -noprompt -keystore "$ks" -storepass android -keypass android \
      -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=dumBot Debug" >/dev/null 2>&1
    echo "No ANDROID_KEYSTORE: signing with a debug key."
  fi
  rm -f "$DIST"/dumbot-android.apk*
  "$tools/apksigner" sign --v4-signing-enabled false --ks "$ks" --ks-pass "pass:$pass" --key-pass "pass:$pass" --ks-key-alias "$alias" \
    --out "$DIST/dumbot-android.apk" "$out/aligned.apk"
  echo "Built $DIST/dumbot-android.apk"
}

# Builds dumBot.app for `target` into `out`, for `platform` (iPhoneOS or iPhoneSimulator): the
# app as a static library, linked into the Swift shell (ios/Host.swift).
ios_app() {
  local target="$1" platform="$2" out="$3"
  echo "Building libdumbot_mobile.a ($target)..."
  IPHONEOS_DEPLOYMENT_TARGET=16.0 cargo build --manifest-path "$HERE/Cargo.toml" --lib --target "$target" "${CARGO_PROFILE[@]}"
  local app="$out/dumBot.app"
  rm -rf "$out"
  mkdir -p "$app"
  local sdk swift_target
  sdk="$(echo "$platform" | tr '[:upper:]' '[:lower:]')"
  case "$platform" in
    iPhoneOS) swift_target=arm64-apple-ios16.0 ;;
    *) swift_target=arm64-apple-ios16.0-simulator ;;
  esac
  echo "Linking the iOS shell..."
  xcrun --sdk "$sdk" swiftc -O -parse-as-library -target "$swift_target" \
    "$HERE/ios/Host.swift" "$HERE/target/$target/$PROFILE/libdumbot_mobile.a" \
    -Xlinker -dead_strip \
    -framework UIKit -framework Metal -framework QuartzCore -framework CoreGraphics \
    -framework CoreText -framework Security -framework Foundation -liconv \
    -o "$app/dumBot"
  sed -e "s/@VERSION@/$VERSION/" -e "s/@PLATFORM@/$platform/" \
    -e "s/@BUNDLE_ID@/${IOS_BUNDLE_ID:-com.vangheem.dumbot}/" "$HERE/ios/Info.plist" > "$app/Info.plist"
  local icons="$out/Assets.xcassets/AppIcon.appiconset"
  mkdir -p "$icons"
  sips -z 1024 1024 "$ROOT/assets/icon.png" --out "$icons/icon.png" >/dev/null
  cat > "$icons/Contents.json" <<'EOF'
{"images":[{"filename":"icon.png","idiom":"universal","platform":"ios","size":"1024x1024"}],"info":{"author":"xcode","version":1}}
EOF
  xcrun actool "$out/Assets.xcassets" --compile "$app" --platform "$sdk" --minimum-deployment-target 16.0 \
    --app-icon AppIcon --output-partial-info-plist "$out/icon.plist" >/dev/null
  # actool's partial plist names the icon files it made; merge it in.
  /usr/libexec/PlistBuddy -c "Delete :CFBundleIcons" "$app/Info.plist" >/dev/null
  /usr/libexec/PlistBuddy -c "Merge $out/icon.plist" "$app/Info.plist" >/dev/null
  plutil -convert binary1 "$app/Info.plist"
}

ios() {
  local out="$HERE/target/ios"
  ios_app aarch64-apple-ios iPhoneOS "$out"
  local app="$out/dumBot.app"
  if [ -n "${IOS_SIGN_IDENTITY:-}" ]; then
    [ -f "${IOS_PROVISIONING_PROFILE:-}" ] || { echo "set IOS_PROVISIONING_PROFILE to sign" >&2; exit 1; }
    cp "$IOS_PROVISIONING_PROFILE" "$app/embedded.mobileprovision"
    local ent="$out/entitlements.plist"
    security cms -D -i "$app/embedded.mobileprovision" > "$out/profile.plist"
    /usr/libexec/PlistBuddy -x -c "Print :Entitlements" "$out/profile.plist" > "$ent"
    codesign --force --sign "$IOS_SIGN_IDENTITY" --entitlements "$ent" "$app"
  else
    echo "No IOS_SIGN_IDENTITY: the .ipa is unsigned (sign it before installing on a device)."
  fi
  rm -rf "$out/Payload"
  mkdir -p "$out/Payload"
  cp -R "$app" "$out/Payload/"
  (cd "$out" && rm -f "$DIST/dumbot-ios.ipa" && zip -q -r "$DIST/dumbot-ios.ipa" Payload)
  echo "Built $DIST/dumbot-ios.ipa"
}

ios_sim() {
  local out="$HERE/target/ios-sim"
  ios_app aarch64-apple-ios-sim iPhoneSimulator "$out"
  codesign --force --sign - "$out/dumBot.app"
  (cd "$out" && rm -f "$DIST/dumbot-ios-simulator.app.zip" && zip -q -r "$DIST/dumbot-ios-simulator.app.zip" dumBot.app)
  echo "Built $DIST/dumbot-ios-simulator.app.zip ($out/dumBot.app)"
}

case "${1:-}" in
  android) android ;;
  ios) ios ;;
  ios-sim) ios_sim ;;
  *) sed -n '2,11p' "$0"; exit 2 ;;
esac
