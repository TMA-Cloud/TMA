#!/usr/bin/env bash
# Install the built .deb on each Linux system TMA Cloud supports, and start the app there from
# the .deb and from the AppImage, as an ordinary user. Needs Docker.
#
#   packaging/linux/test.sh <folder with the packages>
set -euo pipefail
packages="$(cd "$1" && { pwd -W 2>/dev/null || pwd; })"

# Runs in each container, which is where its variables mean something.
# shellcheck disable=SC2016
check='
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends xvfb xauth >/dev/null 2>&1
# Only what the package says it needs, so a missing dependency shows.
apt-get install -y -qq --no-install-recommends /packages/tma-cloud_*_amd64.deb >/dev/null 2>&1
dpkg -s tma-cloud | grep -E "^(Status|Version):"
useradd -m person
cd /home/person
cp /packages/tma-cloud_*_x86_64.AppImage app.AppImage && chown person app.AppImage

# Alive after ten seconds with a window up, or stopped with what it said.
starts() {
  status=0
  su person -c "cd ~ && xvfb-run -a timeout 10 $2" >/tmp/log 2>&1 || status=$?
  if [ "$status" != 124 ]; then echo "FAILED: $1 ended with $status"; tail -20 /tmp/log; exit 1; fi
  echo "ok: $1 runs"
}
starts "the installed app" tma-cloud
starts "the AppImage" "./app.AppImage --appimage-extract-and-run"
apt-get remove -y -qq tma-cloud >/dev/null 2>&1
test ! -e /usr/bin/tma-cloud && echo "ok: removing it leaves no program behind"
'

for system in ubuntu:22.04 debian:12-slim debian:13-slim ubuntu:24.04 ubuntu:26.04; do
  echo "== $system"
  MSYS_NO_PATHCONV=1 docker run --rm -v "$packages:/packages:ro" "$system" bash -c "$check"
done
echo "Linux packages: all passed"
