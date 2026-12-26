#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
[[ $# == 0 ]] || { echo "Usage: $0" >&2; exit 2; }

sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/android-sdk}}
ndk=${ANDROID_NDK_HOME:-$sdk/ndk/27.2.12479018}
tools=${ANDROID_BUILD_TOOLS:-$(find "$sdk/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1)}
platform=${ANDROID_PLATFORM:-$(find "$sdk/platforms" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1)}
llvm=$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin
abi=${ANDROID_ABI:-arm64-v8a}
case "$abi" in
    arm64-v8a) triple=aarch64-linux-android; clang=aarch64-linux-android30-clang; clangxx=aarch64-linux-android30-clang++; suffix=arm64 ;;
    x86_64) triple=x86_64-linux-android; clang=x86_64-linux-android30-clang; clangxx=x86_64-linux-android30-clang++; suffix=x86_64 ;;
    *) echo "Unsupported ABI: $abi" >&2; exit 1 ;;
esac

jar=$platform/android.jar
target=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
out=$target/android/$abi
apk=$root/dist/Vibecord-$suffix.apk
keystore=${ANDROID_KEYSTORE:-$HOME/.android/debug.keystore}
for tool in "$llvm/$clang" "$llvm/llvm-ar" "$llvm/llvm-strip" "$tools/aapt2" "$tools/d8" "$tools/zipalign" "$tools/apksigner"; do
    test -x "$tool" || { echo "Missing Android build tool: $tool" >&2; exit 1; }
done
test -f "$jar" || { echo "Missing Android platform jar: $jar" >&2; exit 1; }
if ! test -f "$keystore"; then
    mkdir -p "$(dirname "$keystore")"
    keytool -genkeypair -keystore "$keystore" -storepass android -alias androiddebugkey \
        -keypass android -dname 'CN=Android Debug,O=Android,C=US' -keyalg RSA \
        -keysize 2048 -validity 10000 >/dev/null
fi

triple_env=${triple//-/_}
export "CC_${triple_env}=$llvm/$clang"
export "CXX_${triple_env}=$llvm/$clangxx"
export "AR_${triple_env}=$llvm/llvm-ar"

cargo build --release -p vibecord-client --lib --target "$triple" \
    --config "target.$triple.linker=\"$llvm/$clang\"" \
    --config "target.$triple.rustflags=[\"-C\", \"link-arg=-Wl,-z,max-page-size=16384\", \"-C\", \"link-arg=-Wl,-z,common-page-size=16384\"]"

winit_android=$(cargo metadata --format-version 1 --filter-platform "$triple" | python3 -c '
import json,sys
packages=json.load(sys.stdin)["packages"]
print(next(p["manifest_path"] for p in packages if p["name"] == "winit-android").rsplit("/",1)[0])
')
java_dir=$winit_android/java
test -d "$java_dir" || { echo "winit-android Java sources not found: $java_dir" >&2; exit 1; }
mapfile -t java_sources < <(find "$java_dir" "$root/android/java" -name '*.java' | sort)
((${#java_sources[@]} > 0)) || { echo "No Android Java sources found" >&2; exit 1; }

rm -rf "$out"
mkdir -p "$out/classes" "$out/dex" "$root/dist"
cp "$target/$triple/release/libvibecord_client.so" "$out/libvibecord_client.so"
"$llvm/llvm-strip" --strip-unneeded "$out/libvibecord_client.so"
libcxx=$ndk/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/$triple/libc++_shared.so
extra_libs=()
if readelf -d "$out/libvibecord_client.so" | grep -q 'NEEDED.*\[libc++_shared\.so\]'; then
    test -f "$libcxx" || { echo "Missing NDK libc++_shared.so: $libcxx" >&2; exit 1; }
    cp "$libcxx" "$out/libc++_shared.so"
    "$llvm/llvm-strip" --strip-unneeded "$out/libc++_shared.so"
    extra_libs+=("$out/libc++_shared.so")
fi
javac -encoding UTF-8 -source 8 -target 8 -Xlint:-options -classpath "$jar" \
    -d "$out/classes" "${java_sources[@]}"
mapfile -t classes < <(find "$out/classes" -name '*.class' | sort)
"$tools/d8" --release --min-api 29 --lib "$jar" --output "$out/dex" "${classes[@]}"
"$tools/aapt2" compile --dir "$root/android/res" -o "$out/resources.zip"
"$tools/aapt2" link -I "$jar" --manifest "$root/android/AndroidManifest.xml" \
    -o "$out/unsigned.apk" "$out/resources.zip"
python3 - "$out/unsigned.apk" "$abi" "$out/dex/classes.dex" "$out/libvibecord_client.so" "${extra_libs[@]}" <<'PY'
import os, subprocess, sys, zipfile
apk_path, abi, dex_path, *so_paths = sys.argv[1:]
system_libs = {
    "libandroid.so", "libc.so", "libdl.so", "liblog.so", "libm.so",
    "libEGL.so", "libGLESv2.so", "libGLESv3.so", "libvulkan.so", "libz.so",
    "libOpenSLES.so", "libaaudio.so", "libmediandk.so", "libjnigraphics.so",
}
packaged = {os.path.basename(p) for p in so_paths}
for p in so_paths:
    out = subprocess.check_output(["readelf", "-d", p], text=True)
    for line in out.splitlines():
        if "(NEEDED)" in line and "[" in line:
            dep = line.split("[", 1)[1].split("]", 1)[0]
            if dep not in system_libs and dep not in packaged:
                raise SystemExit(f"Missing DT_NEEDED library in APK: {dep} (required by {os.path.basename(p)})")
with zipfile.ZipFile(apk_path, 'a', compression=zipfile.ZIP_DEFLATED, compresslevel=9) as apk:
    for p in so_paths:
        apk.write(p, f'lib/{abi}/{os.path.basename(p)}')
    apk.write(dex_path, 'classes.dex')
PY
"$tools/zipalign" -f -P 16 4 "$out/unsigned.apk" "$out/aligned.apk"
"$tools/apksigner" sign --ks "$keystore" --ks-key-alias androiddebugkey \
    --ks-pass pass:android --key-pass pass:android --out "$apk" "$out/aligned.apk"
rm -f "$apk.idsig"
"$tools/apksigner" verify --verbose "$apk" >/dev/null
"$tools/zipalign" -c -P 16 4 "$apk"
chmod 644 "$apk"
ls -lh "$apk"
