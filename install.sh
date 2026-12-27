#!/bin/sh
# Veylo for macOS (Apple Silicon) and Linux (x86_64, ARM64): install, or update to, the latest release.
#   curl -fsSL https://raw.githubusercontent.com/Aleinto97/veylo-releases/main/install.sh | sh
# - macOS: installs Veylo.app to /Applications (or ~/Applications when that isn't writable) and opens it.
# - Linux: installs to ~/.local/lib/veylo, links ~/.local/bin/veylo, registers the desktop launcher and
#   veylo:// deep links (stremio:// too unless another app already opens them), and launches Veylo.
#   No root rights needed.
# Later versions arrive through the Update button inside Veylo.
# From a file you already have (a release download, or tools/release.sh's dist/):
#   sh install.sh ./veylo-linux-x64.tar.gz          (or VEYLO_TARBALL=<file> / VEYLO_ZIP=<file>)
# A SHA256SUMS.txt beside that file is checked too. VEYLO_NO_LAUNCH=1 doesn't open the app;
# VEYLO_INSTALL_DIR / VEYLO_BIN_DIR (Linux) choose other folders.
set -eu
repo=Aleinto97/veylo-releases

# The public half of the key that every release's list of checksums is signed with.
list_key="AAAAC3NzaC1lZDI1NTE5AAAAIOJlPi/M2mqe0EfwHYT4I0ZxtJwAeRWs6uQSMTAb3HRZ"

fail() { echo "$*" >&2; exit 1; }
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print tolower($1)}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print tolower($1)}'
    else
        fail "Refusing to install: neither sha256sum nor shasum is available to verify the download."
    fi
}
# Checks the signature <list>.sig of a release's list of checksums, where OpenSSH 8.1 or newer is
# there to do it; elsewhere the checksums themselves have to do.
check_signature() {
    asked=$(ssh-keygen -Y verify 2>&1 </dev/null || true)
    case "$asked" in
        *"Too few arguments for verify"*) ;;
        *) echo "Note: without a recent ssh-keygen (OpenSSH) only the checksums are checked."; return 0 ;;
    esac
    [ -s "$1.sig" ] || fail "Refusing to install: this release is not signed."
    echo "veylo ssh-ed25519 $list_key" > "$work/signers"
    ssh-keygen -Y verify -f "$work/signers" -I veylo -n veylo-release -s "$1.sig" < "$1" >/dev/null 2>&1 \
        || fail "Refusing to install: this release's signature is not Veylo's."
}

os=$(uname -s)
arch=$(uname -m)
case "$os" in
    Darwin)
        [ "$arch" = arm64 ] || fail "Veylo for macOS needs a Mac with Apple silicon (M1 or later)."
        mac_major=$(sw_vers -productVersion 2>/dev/null | cut -d. -f1 || echo 0)
        if [ -n "$mac_major" ] && [ "$mac_major" -gt 0 ] 2>/dev/null && [ "$mac_major" -lt 15 ] 2>/dev/null; then
            fail "Veylo for macOS requires macOS 15 (Sequoia) or later (found macOS $(sw_vers -productVersion))."
        fi
        asset=veylo-macos-arm64.zip
        os_label=macOS
        ;;
    Linux)
        case "$arch" in
            x86_64|amd64) asset=veylo-linux-x64.tar.gz ;;
            aarch64|arm64) asset=veylo-linux-arm64.tar.gz ;;
            *) fail "Veylo for Linux supports x86_64 and ARM64 (found $arch)." ;;
        esac
        os_label=Linux
        ;;
    *)
        fail "This installer is for macOS and Linux. On Windows, run install.ps1 in PowerShell."
        ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

local_archive=${1:-${VEYLO_TARBALL:-${VEYLO_ZIP:-}}}
if [ -n "$local_archive" ]; then
    [ -f "$local_archive" ] || fail "No such file: $local_archive"
    cp "$local_archive" "$work/$asset"
    sums="$(dirname "$local_archive")/SHA256SUMS.txt"
    if [ -f "$sums" ]; then
        expected=$(awk -v f="$(basename "$local_archive")" '{gsub(/^\*/, "", $2); if ($2 == f) print tolower($1)}' "$sums" | head -1)
        if [ -n "$expected" ]; then
            [ "$(sha256_of "$work/$asset")" = "$expected" ] || fail "Refusing to install: SHA-256 verification failed for $local_archive."
        fi
    fi
else
    echo "Downloading Veylo..."
    # Resolve the latest release tag once so both the archive and SHA256SUMS.txt come from the
    # exact same release even if a new version publishes mid-download.
    latest_url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest" 2>/dev/null || true)
    case "$latest_url" in
        */releases/tag/*)
            tag=${latest_url##*/releases/tag/}
            base="https://github.com/$repo/releases/download/$tag"
            ;;
        *)
            base="https://github.com/$repo/releases/latest/download"
            ;;
    esac
    curl -fL --progress-bar -o "$work/$asset" "$base/$asset" \
        || fail "The latest Veylo release has no $os_label download yet."
    curl -fsSL -o "$work/SHA256SUMS.txt" "$base/SHA256SUMS.txt" \
        || fail "Refusing to install: couldn't download SHA256SUMS.txt to verify the release."
    # (0.25.1 is the last release from before the list was signed.)
    if [ "${tag:-}" != v0.25.1 ]; then
        curl -fsSL -o "$work/SHA256SUMS.txt.sig" "$base/SHA256SUMS.txt.sig" || true
        check_signature "$work/SHA256SUMS.txt"
    fi
    expected=$(awk -v f="$asset" '{gsub(/^\*/, "", $2); if ($2 == f) print tolower($1)}' "$work/SHA256SUMS.txt" | head -1)
    [ -n "$expected" ] || fail "Refusing to install: $asset is missing from SHA256SUMS.txt."
    actual=$(sha256_of "$work/$asset")
    [ "$actual" = "$expected" ] || fail "Refusing to install: SHA-256 verification failed for $asset."
fi

if [ "$os" = Darwin ]; then
    dest=${VEYLO_INSTALL_DIR:-/Applications}
    if [ ! -w "$dest" ]; then dest="$HOME/Applications"; mkdir -p "$dest"; fi
    app="$dest/Veylo.app"
    ditto -x -k "$work/$asset" "$work/unpacked"
    [ -d "$work/unpacked/Veylo.app" ] || fail "The download isn't a Veylo app."

    # A running Veylo from this folder holds its files: close it first (whatever its executable's name).
    pkill -f "$app/Contents/MacOS/" 2>/dev/null && sleep 1 || true
    # The old copy steps aside and comes back if the new one can't take its place.
    old="$app.old.$$"
    if [ -e "$app" ]; then mv "$app" "$old"; fi
    if ! mv "$work/unpacked/Veylo.app" "$app"; then
        rm -rf "$app"
        if [ -e "$old" ]; then mv "$old" "$app"; fi
        fail "Failed to install Veylo into $dest."
    fi
    rm -rf "$old"
    xattr -dr com.apple.quarantine "$app" 2>/dev/null || true

    version=$(defaults read "$app/Contents/Info.plist" CFBundleShortVersionString 2>/dev/null || echo "")
    echo "Veylo $version is installed in $dest."
    if [ -z "${VEYLO_NO_LAUNCH:-}" ]; then
        echo "Opening it now; next time open it from Launchpad, Spotlight or $dest."
        open "$app"
    fi
else
    command -v tar >/dev/null 2>&1 || fail "tar is required to install Veylo on Linux."
    dest=${VEYLO_INSTALL_DIR:-$HOME/.local/lib/veylo}
    dest=${dest%/}
    bin_dir=${VEYLO_BIN_DIR:-$HOME/.local/bin}
    data_home=${XDG_DATA_HOME:-$HOME/.local/share}
    # The launcher and the link in $bin_dir name them from other folders.
    case "$dest" in /*) ;; *) dest="$PWD/$dest" ;; esac
    case "$bin_dir" in /*) ;; *) bin_dir="$PWD/$bin_dir" ;; esac
    case "$data_home" in /*) ;; *) data_home="$HOME/.local/share" ;; esac
    # The whole folder is replaced, so it must be Veylo's own.
    if [ -e "$dest" ] && [ ! -f "$dest/.veylo-bundle" ] && [ ! -f "$dest/veylo" ] && [ -n "$(ls -A "$dest")" ]; then
        fail "Refusing to install: $dest holds other files. Choose a folder of its own, for example VEYLO_INSTALL_DIR=$dest/veylo."
    fi
    # Unpacked beside the target: the swap below is then a rename, which can't stop half-way.
    # Whatever ends this script, a copy moved aside comes back.
    stage="$dest.new.$$" backup="$dest.old.$$"
    trap '[ -e "$dest" ] || [ ! -e "$backup" ] || mv "$backup" "$dest"; rm -rf "$work" "$stage"' EXIT
    trap 'exit 1' HUP INT TERM
    mkdir -p "$stage"
    # (tar reads "\" and ":" in the names it is given as something else.)
    (cd "$stage" && tar -xzf -) < "$work/$asset"
    [ -x "$stage/veylo/veylo" ] && [ -f "$stage/veylo/.veylo-bundle" ] \
        || fail "The download isn't a Veylo Linux bundle."

    if command -v ldd >/dev/null 2>&1; then
        # Verify system shared libraries BEFORE touching an existing installation so a missing
        # dependency never leaves the user without their working copy. (Veylo itself links only
        # glibc and ALSA; a bundle with a lib/ folder brings its own libraries.)
        staged="$stage/veylo"
        missing=$(for f in "$staged/veylo" "$staged"/lib/*.so*; do [ -f "$f" ] && ldd "$f" 2>/dev/null; done \
            | awk '/=> not found/{print $1}' | sort -u | while read -r lib; do [ -e "$staged/lib/$lib" ] || echo "$lib"; done)
        if [ -n "$missing" ]; then
            echo "Missing runtime system libraries for Veylo:" >&2
            printf '  %s\n' "$missing" >&2
            arch_pkgs="" deb_pkgs="" fedora_pkgs=""
            for lib in $missing; do
                case "$lib" in
                    libasound*) arch_pkgs="$arch_pkgs alsa-lib"; deb_pkgs="$deb_pkgs libasound2t64"; fedora_pkgs="$fedora_pkgs alsa-lib" ;;
                    libmpv*) arch_pkgs="$arch_pkgs mpv"; deb_pkgs="$deb_pkgs libmpv2"; fedora_pkgs="$fedora_pkgs mpv-libs" ;;
                    libgtk-3*|libgdk-3*) arch_pkgs="$arch_pkgs gtk3"; deb_pkgs="$deb_pkgs libgtk-3-0t64"; fedora_pkgs="$fedora_pkgs gtk3" ;;
                esac
            done
            if [ -n "$arch_pkgs" ]; then
                echo "Install them first:" >&2
                echo "  Arch / Omarchy:  sudo pacman -S$arch_pkgs" >&2
                echo "  Debian / Ubuntu: sudo apt install$deb_pkgs" >&2
                echo "  Fedora:          sudo dnf install$fedora_pkgs" >&2
            else
                echo "Install the packages that provide them with your distribution's package manager." >&2
            fi
            exit 1
        fi
    fi
    # ldd says nothing useful about a system whose C library is too old: the program has to start.
    "$stage/veylo/veylo" --version >/dev/null 2>&1 \
        || fail "This Veylo can't start here: it needs glibc 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40, Arch). Nothing was changed."
    # Veylo draws with OpenGL (EGL or GLX) and reads the keyboard through xkbcommon; both are opened
    # at run time, so ldd can't see them. Warn (don't stop): most desktops have them.
    if command -v ldconfig >/dev/null 2>&1; then
        libs=$(ldconfig -p 2>/dev/null || true)
        if [ -n "$libs" ]; then
            case "$libs" in *libEGL.so.1*|*libGL.so.1*) ;; *) echo "Note: no OpenGL driver found (libEGL.so.1 / libGL.so.1): install Mesa (Debian/Ubuntu: libegl1 libgl1-mesa-dri; Arch: mesa)." >&2 ;; esac
            case "$libs" in *libxkbcommon.so.0*) ;; *) echo "Note: libxkbcommon.so.0 not found: install libxkbcommon (Debian/Ubuntu: libxkbcommon0)." >&2 ;; esac
        fi
    fi

    # A running Veylo from this folder would stay open as the old version: close it first. By its
    # program file, not its command line: it is started through $bin_dir/veylo.
    exe=$(readlink -f "$dest/veylo" 2>/dev/null || true)
    closed=
    for p in /proc/[0-9]*; do
        if [ -n "$exe" ] && [ "$(readlink "$p/exe" 2>/dev/null)" = "$exe" ] && kill "${p#/proc/}" 2>/dev/null; then closed=1; fi
    done
    if [ -n "$closed" ]; then sleep 1; fi

    mkdir -p "$(dirname "$dest")" "$bin_dir" "$data_home/applications" \
        "$data_home/icons/hicolor/512x512/apps" "$data_home/icons/hicolor/scalable/apps"

    if [ -d "$dest.old" ] && [ -f "$dest.old/.veylo-bundle" ]; then
        rm -rf "$dest.old"
    fi
    if [ -e "$dest" ]; then
        mv "$dest" "$backup"
    fi
    mv "$stage/veylo" "$dest" || fail "Failed to install Veylo into $dest."
    rm -rf "$backup"

    ln -sfn "$dest/veylo" "$bin_dir/veylo"
    [ -f "$dest/icons/veylo.png" ] && cp "$dest/icons/veylo.png" "$data_home/icons/hicolor/512x512/apps/veylo.png"
    [ -f "$dest/icons/veylo.svg" ] && cp "$dest/icons/veylo.svg" "$data_home/icons/hicolor/scalable/apps/veylo.svg"

    # veylo:// always; stremio:// only when no other app (Stremio itself) handles it already, or
    # with VEYLO_STREMIO_HANDLER=1.
    schemes="x-scheme-handler/veylo"
    stremio_handler=$(xdg-mime query default x-scheme-handler/stremio 2>/dev/null || true)
    if [ "${VEYLO_STREMIO_HANDLER:-}" = 1 ] || [ -z "$stremio_handler" ] || [ "$stremio_handler" = veylo.desktop ]; then
        schemes="x-scheme-handler/stremio $schemes"
    elif [ "${VEYLO_STREMIO_HANDLER:-}" != 0 ]; then
        echo "stremio:// links stay with $stremio_handler (VEYLO_STREMIO_HANDLER=1 gives them to Veylo)."
    fi
    # shellcheck disable=SC2086 # one word per scheme
    mime_types=$(printf '%s;' $schemes)

    # A path with a space or another special character stands in quotes there (Desktop Entry
    # Specification: `"`, "`", "$" and "\" escaped, each backslash written twice, "%" doubled).
    start="$bin_dir/veylo"
    case "$start" in
        *[!A-Za-z0-9/._+@,:=-]*)
            start="\"$(printf '%s' "$start" | sed 's/\\/\\\\\\\\/g; s/["`$]/\\\\&/g; s/%/%%/g')\"" ;;
    esac
    cat > "$data_home/applications/veylo.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Veylo
Comment=Films and series
Exec=$start %u
Icon=veylo
Terminal=false
Categories=AudioVideo;Video;Player;
MimeType=$mime_types
StartupWMClass=veylo
EOF

    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$data_home/applications" >/dev/null 2>&1 || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f "$data_home/icons/hicolor" >/dev/null 2>&1 || true
    # shellcheck disable=SC2086 # one word per scheme
    command -v xdg-mime >/dev/null 2>&1 && xdg-mime default veylo.desktop $schemes >/dev/null 2>&1 || true

    version=$(cat "$dest/.veylo-bundle" 2>/dev/null || echo "")
    echo "Veylo $version is installed in $dest (linked at $bin_dir/veylo)."
    case ":$PATH:" in
        *":$bin_dir:"*) ;;
        *) echo "Note: add $bin_dir to your PATH to launch 'veylo' from any shell." ;;
    esac
    if [ -z "${VEYLO_NO_LAUNCH:-}" ]; then
        echo "Opening it now; next time launch 'veylo' or pick Veylo from your application launcher."
        nohup "$bin_dir/veylo" >/dev/null 2>&1 </dev/null &
    fi
fi
