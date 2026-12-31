#!/usr/bin/env bash
# Installs, runs and removes Tern's .rpm and .deb in the oldest and newest
# distributions they support, with each one's own package manager.
#
#   tools/smoke/packages.sh DIR VERSION ARCH
#
# DIR holds Tern-VERSION-linux-ARCH.rpm and .deb (package-tern-linux.sh);
# ARCH (x86_64 or arm64) must be the host's: the containers run Tern.
set -euo pipefail

if (($# != 3)); then
	echo "usage: $0 DIR VERSION ARCH" >&2
	exit 2
fi
dir=$(cd "$1" && pwd)
version=$2
name=Tern-$version-linux-$3

# Runs $2 (installs /packages/$name.*) and $3 (removes tern) in image $1.
# Weak dependencies stay out: Tern must start with the required ones alone.
smoke() {
	echo "== $1"
	# shellcheck disable=SC2016
	docker run --rm -v "$dir:/packages:ro" "$1" sh -euc '
		eval "$2" >/dev/null
		tern --version
		tern --version | grep -qF "$1"
		test -f /usr/share/applications/so.stencil.tern.desktop
		eval "$3" >/dev/null
		if test -e /usr/bin/tern; then echo "removing the package left /usr/bin/tern" >&2; exit 1; fi
	' sh "$version" "$2" "$3"
}

apt="apt-get update && apt-get install -y --no-install-recommends /packages/$name.deb"
dnf="dnf install -y --setopt=install_weak_deps=False /packages/$name.rpm"
smoke debian:bookworm "$apt" 'apt-get remove -y tern'
smoke debian:trixie "$apt" 'apt-get remove -y tern'
smoke ubuntu:24.04 "$apt" 'apt-get remove -y tern'
smoke almalinux:8 "$dnf" 'dnf remove -y tern'
smoke fedora:45 "$dnf" 'dnf remove -y tern'
