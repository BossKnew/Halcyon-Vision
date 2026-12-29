cmake_minimum_required(VERSION 3.21)
project(halcyon_remote LANGUAGES C CXX)
set(CMAKE_MSVC_RUNTIME_LIBRARY MultiThreaded)
set(DEPS "" CACHE PATH "x64 static dependency prefix")
find_package(SDL3 CONFIG REQUIRED PATHS "${DEPS}/share/sdl3" NO_DEFAULT_PATH)
file(GLOB CORE lib/src/*.c)
list(FILTER CORE EXCLUDE REGEX "/(aia|aia_openssl|ffmpegdecoder|pidecoder|opusencoder)\\.c$")
file(GLOB GF third-party/gf-complete/src/gf*.c)
list(FILTER GF EXCLUDE REGEX "gf_method.c$")
add_executable(halcyon-remote remote.cpp local.c ${CORE} ${GF}
    lib/src/remote/rudp.c lib/src/remote/rudpsendbuffer.c lib/protobuf/takion.pb.c
    third-party/nanopb/pb_common.c third-party/nanopb/pb_encode.c third-party/nanopb/pb_decode.c
    third-party/jerasure/src/galois.c third-party/jerasure/src/jerasure.c
    third-party/jerasure/src/reed_sol.c third-party/jerasure/src/cauchy.c third-party/jerasure/src/liberation.c)
target_compile_features(halcyon-remote PRIVATE cxx_std_20)
target_compile_options(halcyon-remote PRIVATE /MP /utf-8)
target_compile_definitions(halcyon-remote PRIVATE PB_C99_STATIC_ASSERT _CRT_SECURE_NO_WARNINGS
    NOMINMAX WIN32_LEAN_AND_MEAN CHIAKI_VERSION="1.10.1" CHIAKI_VERSION_MAJOR=1 CHIAKI_VERSION_MINOR=10 CHIAKI_VERSION_PATCH=1)
target_include_directories(halcyon-remote PRIVATE lib/include lib/protobuf third-party/nanopb
    third-party/gf-complete/include third-party/jerasure/include "${DEPS}/include")
target_link_libraries(halcyon-remote PRIVATE SDL3::SDL3-static "${DEPS}/lib/opus.lib"
    "${DEPS}/lib/libcrypto.lib" bcrypt ws2_32 iphlpapi crypt32)
