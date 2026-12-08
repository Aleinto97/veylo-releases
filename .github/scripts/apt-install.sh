#!/usr/bin/env bash
# apt-get install for CI runners that can't hang a job: each attempt has a hard time limit, and
# after a stalled or failed attempt the next one uses another Ubuntu mirror (the runner's regional
# mirror has trickled a 25 MB package for 20+ minutes). Usage: apt-install.sh [apt flags] packages...
set -u
opts=(-o Acquire::Retries=3 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30)
arch=$(dpkg --print-architecture 2>/dev/null || uname -m)
if [[ "$arch" == "arm64" || "$arch" == "aarch64" || "$arch" == "armhf" ]]; then
  mirrors=("" "http://ports.ubuntu.com/ubuntu-ports" "http://ftp.uni-stuttgart.de/ubuntu-ports")
else
  mirrors=("" "http://archive.ubuntu.com/ubuntu" "http://mirrors.edge.kernel.org/ubuntu")
fi
for attempt in 1 2 3; do
  mirror=${mirrors[$((attempt - 1))]}
  if [[ -n $mirror ]]; then
    echo "::warning::apt attempt $((attempt - 1)) stalled or failed; retrying from $mirror"
    # GitHub's images point apt at a mirror list (mirror+file:/etc/apt/apt-mirrors.txt); other
    # images name the mirror in the sources themselves.
    if [[ -f /etc/apt/apt-mirrors.txt ]]; then echo "$mirror/" | sudo tee /etc/apt/apt-mirrors.txt >/dev/null; fi
    sudo sed -i -E "s#https?://[A-Za-z0-9.-]*ubuntu\.com/ubuntu(-ports)?/?#$mirror/#g; s#https?://mirrors\.edge\.kernel\.org/ubuntu/?#$mirror/#g; s#https?://ftp\.uni-stuttgart\.de/ubuntu-ports/?#$mirror/#g" \
      /etc/apt/sources.list /etc/apt/sources.list.d/*.sources /etc/apt/sources.list.d/*.list 2>/dev/null || true
    sudo dpkg --configure -a || true
  fi
  if timeout 180 sudo apt-get "${opts[@]}" update &&
     timeout 480 sudo apt-get "${opts[@]}" install -y "$@"; then
    exit 0
  fi
done
echo "::error::apt-get install failed on every mirror"
exit 1
