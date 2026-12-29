#!/usr/bin/env bash
# Run in an MSYS2 UCRT64 shell. All generated files stay under target/.
set -euo pipefail
project=$(cd "$(dirname "$0")/.." && pwd)
sdk_root=$(cygpath -u "${HALCYON_SDK_ROOT:-$project/sdk}")
source_dir=$(cd "$sdk_root/FFmpeg/FFmpeg-n9.1" && pwd)
[[ $(cat "$source_dir/RELEASE") == 9.1 ]]
prefix="$project/target/ffmpeg-sdk"
build="$project/target/ffmpeg-build"
runtime="$project/target/ffmpeg-runtime"
mkdir -p "$build" "$runtime"
cd "$build"
if [[ ! -f ffbuild/config.mak || "$source_dir/configure" -nt ffbuild/config.mak || "$project/scripts/build-ffmpeg.sh" -nt ffbuild/config.mak ]]; then
    "$source_dir/configure" --prefix="$prefix" --enable-shared --disable-static --disable-debug \
        --disable-autodetect --enable-d3d12va --enable-libdav1d --enable-zlib --disable-network --disable-programs \
        --disable-doc --disable-avdevice --disable-avfilter --disable-encoders --disable-muxers --enable-muxer=mp4,mov,matroska,webm
fi
make -j"${NUMBER_OF_PROCESSORS:-8}"
make install
g++ -std=c++20 -O2 -shared -static-libgcc -static-libstdc++ -I"$prefix/include" \
    "$project/native/ffmpeg.cpp" -L"$prefix/lib" -lavformat -lavcodec -lswscale -lswresample -lavutil \
    -o "$runtime/halcyon_decoder.dll"
cp "$prefix"/bin/*.dll "$runtime/"
# Collect the UCRT64 dependencies of these exact binaries, including dav1d.
for dll in "$runtime"/*.dll; do
    ldd "$dll" | awk '/=> \/ucrt64\/bin\// { print $3 }' | while read -r dependency; do
        cp -u "$dependency" "$runtime/"
    done
done
cp "$source_dir/COPYING.LGPLv2.1" "$runtime/FFmpeg-LGPL-2.1.txt"
cp /ucrt64/share/licenses/dav1d/COPYING "$runtime/dav1d-COPYING.txt"
cp /ucrt64/share/licenses/zlib/LICENSE "$runtime/zlib-LICENSE.txt"
cp /ucrt64/share/licenses/libgcc/COPYING.RUNTIME "$runtime/GCC-Runtime-Exception.txt"
cp /ucrt64/share/licenses/libgcc/COPYING3 "$runtime/GCC-GPL-3.txt"
cp /ucrt64/share/licenses/libwinpthread/COPYING "$runtime/winpthreads-COPYING.txt"
