# Halcyon Remote Play helper

These instructions apply to the prepared source tree in `runtime/remote/source.zip`. To build from the repository, see the Remote Play section of `docs/build.md`.

The executable is built from chiaki-ng 1.10.1's C library and runs as a separate process. It exchanges a single local request and binary media through inherited standard I/O. The source package contains the patched library, generated nanopb files, the Halcyon adapter and the dependency sources. The helper is distributed under the AGPL-3.0-only terms with the OpenSSL exception in LICENSES. See COPYING for the full license.

Halcyon changes dated 2026-12-14 include the standalone front end, an MSVC compatibility patch derived from Veyra 2.2.5, the direct-only implementations in local.c, and removal of the certificate preflight dependency from common.c. The MSVC patch is already applied. The upstream GUI, OAuth code, Internet session broker and STUN implementations are excluded. Only private IPv4 literals are accepted. No password or token is needed.

## Build

Use an x64 MSVC developer prompt, CMake 3.21 or newer and a release-only static dependency prefix with the static CRT. Build SDL 3.4.14 and Opus 1.6.1 from the tarballs under dependencies using their CMake install targets. Configure SDL with SDL_SHARED=OFF and SDL_STATIC=ON. Build OpenSSL 3.6.4 using Configure VC-WIN64A no-shared and nmake install_sw. The prefix must contain include, lib/opus.lib, lib/libcrypto.lib and share/sdl3/SDL3Config.cmake. The original build uses the vcpkg static x64 triplet with these versions.

```
cmake -S . -B build -A x64 -DDEPS=C:/path/to/static/prefix
cmake --build build --config Release
```

## Protocol

The parent starts one hidden child for each registration or stream. The first request line is ASCII. Model is 4 or 5. The pair command takes model, IP, numeric account identifier and eight-digit link code. On success the child writes the 16-byte registration key and 16-byte RP key. The stream command takes model, IP, resolution preset 1–4, fps, kbps, codec, controller setting and an optional console passcode (a dash means absent), followed by the 32 binary key bytes. Keep stdin open for the stream lifetime. Each record has a one-byte type, a little-endian uint32 length and that many bytes. V and H contain H.264 and HEVC Annex B data. A carries 48 kHz stereo signed little-endian PCM. B indicates that the console has blocked the display. Closing stdin stops the stream.
