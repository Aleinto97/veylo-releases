#!/usr/bin/env bash
# Xcode runs this after embedding Flutter, for all Runner build configurations.
set -euo pipefail
export PATH="/opt/homebrew/bin:/usr/local/bin:$PATH"

if ! command -v brew >/dev/null || ! command -v dylibbundler >/dev/null; then
    echo 'error: Run brew install mpv dylibbundler before building Veylo.' >&2
    exit 1
fi
mpv_prefix=$(brew --prefix mpv)
mpv="$mpv_prefix/lib/libmpv.2.dylib"
if [ ! -f "$mpv" ]; then
    echo 'error: Homebrew libmpv.2.dylib is missing. Run brew install mpv.' >&2
    exit 1
fi

frameworks="$TARGET_BUILD_DIR/$FRAMEWORKS_FOLDER_PATH"
notices="$TARGET_BUILD_DIR/$UNLOCALIZED_RESOURCES_FOLDER_PATH/licenses/homebrew"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
stage="$work/Frameworks"
mkdir -p "$stage"
cp -L "$mpv" "$stage/libmpv.2.dylib"
chmod u+w "$stage/libmpv.2.dylib"

brew_prefix=$(brew --prefix)
search=(-s "$brew_prefix/lib")
formulas=$(brew deps --formula --installed mpv)
for formula in mpv $formulas; do
    search+=(-s "$(brew --prefix "$formula")/lib")
done
# libmpv is opened by path at runtime, so rewrite its dependencies from the dylib itself.
dylibbundler -of -b -x "$stage/libmpv.2.dylib" -d "$stage" \
    -p @executable_path/../Frameworks/ "${search[@]}" </dev/null

for lib in "$stage"/*.dylib; do
    [ -f "$lib" ] || continue
    if [ ! -L "$lib" ]; then
        install_name_tool -id "@executable_path/../Frameworks/${lib##*/}" "$lib"
        # dylibbundler may leave duplicate or absolute Homebrew rpaths.
        otool -l "$lib" | awk '/cmd LC_RPATH/{getline; getline; print $2}' | sort -u |
        while IFS= read -r rpath; do
            case "$rpath" in
                "$brew_prefix"/*|/usr/local/*)
                    while otool -l "$lib" | awk '/cmd LC_RPATH/{getline; getline; print $2}' | grep -Fx "$rpath" >/dev/null; do
                        install_name_tool -delete_rpath "$rpath" "$lib"
                    done ;;
            esac
        done
    fi
    # dylibbundler can add the same rpath twice, and dyld refuses to load a library that has one
    # twice ("duplicate LC_RPATH", CI): keep one of each (as tools/build-macos.sh does).
    if [ ! -L "$lib" ]; then
        otool -l "$lib" | awk '/cmd LC_RPATH/{getline; getline; print $2}' | sort | uniq -d |
        while IFS= read -r dup; do
            while [ "$(otool -l "$lib" | awk '/cmd LC_RPATH/{getline; getline; print $2}' | grep -c -x -F "$dup")" -gt 1 ]; do
                install_name_tool -delete_rpath "$dup" "$lib" 2>/dev/null
            done
        done
    fi
    # All non-system load paths must resolve to a dylib in the staged bundle.
    otool -L "$lib" | tail -n +2 | awk '{print $1}' |
    while IFS= read -r dependency; do
        case "$dependency" in
            /usr/lib/*|/System/Library/*) ;;
            @executable_path/../Frameworks/*)
                test -f "$stage/${dependency##*/}" || {
                    echo "error: Missing bundled dependency $dependency" >&2
                    exit 1
                } ;;
            *)
                echo "error: ${lib##*/} still links outside the bundle: $dependency" >&2
                exit 1 ;;
        esac
    done
    if [ ! -L "$lib" ]; then
        codesign --force --sign "${EXPANDED_CODE_SIGN_IDENTITY:--}" "$lib"
    fi
done

# Keep the bottle recipes and licence files beside the app's other notices.
# Only include formulae owning one of the bundled libraries.
mkdir -p "$work/notices"
for formula in mpv $formulas; do
    prefix=$(brew --prefix "$formula")
    for lib in "$prefix"/lib/*.dylib; do
        [ -f "$stage/${lib##*/}" ] || continue
        short_name=${formula##*/}
        printf '%s\n' "$formula" >> "$work/notices/FORMULAE.txt"
        for notice in "$prefix"/LICENSE* "$prefix"/COPYING* "$prefix"/Copyright*; do
            if [ -f "$notice" ]; then
                cp "$notice" "$work/notices/$short_name-${notice##*/}"
            fi
        done
        cp "$prefix/.brew/$short_name.rb" "$work/notices/$short_name.rb"
        break
    done
done

mkdir -p "$frameworks" "$notices"
dylib_list="$TARGET_TEMP_DIR/veylo-mpv-dylibs.txt"
if [ -f "$dylib_list" ]; then
    while IFS= read -r previous; do
        rm -f "$frameworks/$previous"
    done < "$dylib_list"
fi
: > "$dylib_list"
for lib in "$stage"/*.dylib; do
    cp -P "$lib" "$frameworks/"
    printf '%s\n' "${lib##*/}" >> "$dylib_list"
done
rm -rf "$notices"
mv "$work/notices" "$notices"
