#!/bin/sh
# Check what ezharness needs on this computer. It only looks: nothing is installed or changed.
# Exit code 0 when everything needed is there, 1 when something needed is missing.
# With --build, what a build needs counts too.

missing=0
unbuilt=0
family=other
if [ -r /etc/os-release ]; then
    ids=$(. /etc/os-release; echo "$ID $ID_LIKE")
    case " $ids " in
        *" debian "*|*" ubuntu "*) family=debian ;;
        *" fedora "*|*" rhel "*|*" centos "*) family=fedora ;;
        *" arch "*) family=arch ;;
    esac
fi

# The package for a tool on this system, or nothing if we don't know it.
package() {
    case "$family:$1" in
        debian:cc) echo build-essential ;;
        fedora:cc) echo gcc gcc-c++ make ;;
        arch:cc) echo base-devel ;;
        debian:node) echo nodejs npm ;;
        fedora:node) echo nodejs npm ;;
        arch:node) echo nodejs npm ;;
        arch:python3) echo python ;;
        debian:gpg|arch:gpg) echo gnupg ;;
        fedora:gpg) echo gnupg2 ;;
        debian:gs|fedora:gs|arch:gs) echo ghostscript ;;
        debian:tesseract) echo tesseract-ocr ;;
        arch:tesseract) echo tesseract tesseract-data-eng ;;
        fedora:ffmpeg) echo ffmpeg-free ;;
        other:*) ;;
        *) echo "$1" ;;
    esac
}

get() {
    case "$family" in
        debian) echo "sudo apt install $(package "$1")" ;;
        fedora) echo "sudo dnf install $(package "$1")" ;;
        arch) echo "sudo pacman -S $(package "$1")" ;;
        *) echo "Install $1 with your system's package manager." ;;
    esac
}

line() {
    printf '  %-8s %s\n' "$1" "$2"
    [ -n "$3" ] && printf '           %s\n' "$3"
    return 0
}

# Is version $1 (like 1.96.0 or v22.1.0) at least $2.$3?
at_least() {
    v=${1#v}
    major=${v%%.*}
    rest=${v#*.}
    minor=${rest%%.*}
    case "$major$minor" in *[!0-9]*|'') return 1 ;; esac
    [ "$major" -gt "$2" ] || { [ "$major" -eq "$2" ] && [ "$minor" -ge "$3" ]; }
}

echo "Needed"

if read -r os < /proc/sys/kernel/ostype 2>/dev/null && [ "$os" = Linux ]; then
    line ok "Linux"
else
    line missing "Linux" "ezharness runs on Linux only."
    missing=1
fi

if command -v git >/dev/null 2>&1; then
    line ok "git"
else
    line missing "git" "$(get git)"
    missing=1
fi

if command -v python3 >/dev/null 2>&1; then
    version=$(python3 -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2>/dev/null)
    if at_least "$version" 3 10; then
        line ok "Python $version"
    else
        line missing "Python 3.10 or newer (this is $version)" "$(get python3)"
        missing=1
    fi
else
    line missing "Python 3.10 or newer" "$(get python3)"
    missing=1
fi

echo
echo "Needed only to build it yourself. ./install --download doesn't need these"

lacks=no
[ "$1" = --build ] && lacks=missing
if command -v cargo >/dev/null 2>&1; then
    said=$(cargo --version 2>/dev/null)
    version=${said#cargo }
    version=${version%% *}
    if at_least "$version" 1 96; then
        line ok "Rust $version"
    else
        line "$lacks" "Rust 1.96 or newer (this is $version)" "rustup update"
        unbuilt=1
    fi
elif [ -x "$HOME/.cargo/bin/cargo" ]; then
    line "$lacks" "Rust is installed, but not on your PATH" "Open a new terminal, or run: . \"\$HOME/.cargo/env\""
    unbuilt=1
else
    line "$lacks" "Rust 1.96 or newer" "curl -sSf https://sh.rustup.rs | sh"
    unbuilt=1
fi

if command -v cc >/dev/null 2>&1; then
    line ok "C compiler"
else
    line "$lacks" "C compiler" "$(get cc)"
    unbuilt=1
fi

echo
echo "Recommended"

if ! command -v bwrap >/dev/null 2>&1; then
    line missing "bubblewrap, the sandbox" "$(get bubblewrap)"
    line "" "Without it, commands are kept in by Landlock, which is weaker, and plugin tools don't run."
elif bwrap --ro-bind / / --unshare-user --unshare-pid true >/dev/null 2>&1; then
    line ok "bubblewrap, the sandbox"
else
    line blocked "bubblewrap is installed, but this system doesn't let it start"
    if [ "$family" = debian ]; then
        line "" "On Ubuntu 23.10 and newer it needs a rule that comes with Ubuntu: see docs/install.md#the-sandbox"
    else
        line "" "Unprivileged user namespaces are turned off. See docs/install.md#the-sandbox"
    fi
fi

echo
echo "Optional, for the features named"

# A tool that only some features use: name, what it's for, and how to get it.
optional() {
    if command -v "$1" >/dev/null 2>&1; then
        printf '  %-8s %-12s %s\n' ok "$2" "$3"
    else
        printf '  %-8s %-12s %s\n' no "$2" "$3"
        printf '           %s\n' "$4"
    fi
}

optional node Node "plugins that run MCP servers" "$(get node)"
optional uv uv "memory's local learning model, and Python MCP servers" "curl -LsSf https://astral.sh/uv/install.sh | sh"
optional ffmpeg ffmpeg "voice notes and spoken replies" "$(get ffmpeg)"
optional gpg GnuPG "nightly encrypted backups" "$(get gpg)"
optional gs Ghostscript "PDFs in the documents plugin" "$(get gs)"
optional tesseract Tesseract "scanned pages in the documents plugin" "$(get tesseract)"

echo
if [ "$missing" = 1 ]; then
    echo "Install what's missing under Needed, then run scripts/check.sh again."
elif [ "$unbuilt" = 0 ]; then
    echo "Everything ezharness needs is here. Next: ./install --download, or ./install to build it yourself"
elif [ "$1" = --build ]; then
    echo "Install what a build needs, then run ./install again. Or download it: ./install --download"
    missing=1
else
    echo "Everything ezharness needs is here. Next: ./install --download"
fi
exit "$missing"
