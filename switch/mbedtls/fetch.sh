#!/bin/sh
# Downloads the exact version of mbedTLS that the console uses.
set -eu
version=4.1.2
sha256=392215e5e4846df04e2f4c4516079303bd73edde837d8f3e68fb4d4d7ddf0126

cd "$(dirname "$0")"
if [ -e "mbedtls-$version" ]; then
    exit 0
fi
mkdir -p build
archive=build/mbedtls-$version.tar.bz2
curl -fsSL --retry 3 -o "$archive" \
    "https://github.com/Mbed-TLS/mbedtls/releases/download/mbedtls-$version/mbedtls-$version.tar.bz2"
echo "$sha256  $archive" | sha256sum -c - >/dev/null
# Extracted elsewhere first, so that an interrupted run is not taken for a
# finished one.
tar -xjf "$archive" -C build
mv "build/mbedtls-$version" .
