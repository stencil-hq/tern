#!/usr/bin/env bash
# Builds Tern's .rpm and .deb packages from a glibc tarball.
#
#   tools/build/package-tern-linux.sh TARBALL VERSION ARCH OUT_DIR
#
#   tools/build/package-tern-linux.sh dist/Tern-0.1.0-linux-arm64.tar.gz 0.1.0 arm64 dist
#
# ARCH is x86_64 or arm64. Unpacks TARBALL (package-tern.sh's tern/ folder:
# tern, LICENSE, THIRD-PARTY-NOTICES.txt; it fails when one is missing) and
# packages those files with the desktop entries and icons as
# tools/build/tern-nfpm.yaml lays them out under /usr. Writes
# OUT_DIR/Tern-VERSION-linux-ARCH.rpm and .deb, printing each path. Runs on
# Linux of either arch with nFPM (pinned below), which needs neither rpm nor
# dpkg and runs nothing from the package.
#
# The packages carry the tarball's own executable. Run from /usr, it leaves
# updates and the desktop entries to the package manager
# (app/tern/src/firstrun.rs, `packaged`).
set -euo pipefail

if (($# != 4)); then
	echo "usage: $0 TARBALL VERSION ARCH OUT_DIR" >&2
	exit 2
fi
tarball=$1
version=$2
arch=$3
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$4"
out=$(cd "$4" && pwd)
case $arch in
x86_64) goarch=amd64 ;;
arm64) goarch=arm64 ;;
*)
	echo "$0: unknown arch $arch" >&2
	exit 2
	;;
esac

nfpm_version=2.49.2
case $(uname -m) in
x86_64)
	nfpm_arch=x86_64
	nfpm_sum=494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15
	;;
aarch64)
	nfpm_arch=arm64
	nfpm_sum=c8fbda66464c76d0dff238ac6edbca5d818c14b333a10611f7dd9a492b7cefde
	;;
*)
	echo "$0: no nFPM for $(uname -m) hosts" >&2
	exit 1
	;;
esac

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
tar -xzf "$tarball" -C "$stage"
for file in tern LICENSE THIRD-PARTY-NOTICES.txt; do
	if [[ ! -f $stage/tern/$file ]]; then
		echo "$0: $tarball holds no tern/$file" >&2
		exit 1
	fi
done
curl -fsSL --retry 3 -o "$stage/nfpm.tar.gz" \
	"https://github.com/goreleaser/nfpm/releases/download/v$nfpm_version/nfpm_${nfpm_version}_Linux_$nfpm_arch.tar.gz"
sha256sum -c - >&2 <<<"$nfpm_sum  $stage/nfpm.tar.gz"
tar -xzf "$stage/nfpm.tar.gz" -C "$stage" nfpm

cd "$root"
for format in rpm deb; do
	package=$out/Tern-$version-linux-$arch.$format
	TERN_ARCH=$goarch TERN_VERSION=$version TERN_PACKAGE=$stage/tern \
		"$stage/nfpm" package --config tools/build/tern-nfpm.yaml --packager "$format" --target "$package" >&2
	echo "$package"
done
