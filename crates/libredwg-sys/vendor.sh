#!/bin/sh
# SPDX-FileCopyrightText: 2026 Jamie Jahn
# SPDX-License-Identifier: GPL-3.0-or-later
# Recreate libredwg/ from a LibreDWG master snapshot: the decoder and encoder
# sources, with the patches applied. Maintainers only; builds use the
# checked-in copy. Run gen-bindings.sh afterwards if a patch changes
# include/dwg.h.
#
# There is no release with the fixes after 0.14 yet (NEWS: "0.14.1"), so this
# takes a commit's GitHub archive. GitHub does not promise that archive bytes
# stay identical forever; if the checksum ever fails for this commit, compare
# the extracted tree with a git checkout of it before updating SHA256.
set -eu
COMMIT=0459dc33eb97c676e5fb702298eed91cc8a833b0 # master, 2026-11-26
SHA256=e1935615852f8afe293470f40e13bb9fcc6028d612ea70646258d2ecf5238b56
URL="https://github.com/LibreDWG/libredwg/archive/${COMMIT}.tar.gz"
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

curl -fsSL -o "$WORK/src.tar.gz" "$URL"
echo "${SHA256}  $WORK/src.tar.gz" | shasum -a 256 -c -
tar -xzf "$WORK/src.tar.gz" -C "$WORK"
SRC="$WORK/libredwg-${COMMIT}"

DEST="$HERE/libredwg"
rm -rf "$DEST"
mkdir -p "$DEST/include" "$DEST/src/codepages" "$DEST/programs"
cp "$SRC/COPYING" "$SRC/AUTHORS" "$SRC/NEWS" "$DEST/"
echo "$COMMIT" > "$DEST/COMMIT"
cp "$SRC/include/dwg.h" "$SRC/include/dwg_api.h" "$DEST/include/"
cp "$SRC/programs/my_stat.h" "$DEST/programs/"
# the library sources of build.rs, and every header and spec they include
for f in dwg common codepages bits mman logging decode decode2 decode_r11 decode_r2007 \
         downconvert reedsolomon print free acds hash dynapi classes dwg_api objects geom \
         encode encode2 encode_acds encode_r2007 dxfclasses; do
    cp "$SRC/src/$f.c" "$DEST/src/"
done
# build.rs writes version.c from it
cp "$SRC/src/version.c.in" "$DEST/src/"
cp "$SRC"/src/*.h "$SRC"/src/*.spec "$SRC"/src/*.inc "$DEST/src/"
cp "$SRC"/src/codepages/*.h "$DEST/src/codepages/"

for patch in acds-keep-section add-mesh-material entity-material \
             embedded-mtext-reactors surface-acis disable-dxf-build \
             encode-buffer-growth add-layer-flags exact-default-doubles; do
    patch -s -p1 -d "$DEST" < "$HERE/patches/libredwg-${patch}.patch"
done
echo "Vendored LibreDWG ${COMMIT} into $DEST"
