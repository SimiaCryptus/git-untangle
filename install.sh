#!/bin/sh
# git-untangle installer
#
# Pipe to a shell:
#   curl -fsSL https://raw.githubusercontent.com/SimiaCryptus/git-untangle/main/install.sh | sh
#
# Or source directly in your current shell (also updates PATH immediately):
#   . /dev/stdin <<EOF
#   $(curl -fsSL https://raw.githubusercontent.com/SimiaCryptus/git-untangle/main/install.sh)
#   EOF
#   # In bash/zsh:
#   source <(curl -fsSL https://raw.githubusercontent.com/SimiaCryptus/git-untangle/main/install.sh)
#
# Environment variables:
#   GIT_UNTANGLE_VERSION      Pin a specific release tag (e.g. v0.1.0). Defaults to latest.
#   GIT_UNTANGLE_INSTALL_DIR  Installation directory. Defaults to ${XDG_BIN_HOME:-$HOME/.local/bin}.
#   GIT_UNTANGLE_REPO         GitHub owner/repo. Defaults to SimiaCryptus/git-untangle.
#   GIT_UNTANGLE_SKIP_VERIFY  Set to 1 to skip SHA-256 checksum verification.
#   GITHUB_TOKEN              Optional GitHub token for API fallback requests.

# Wrapped in functions so partial downloads never execute and sourcing never
# calls `exit` or mutates the caller's shell options.

_gu_log() {
    printf '%s\n' "git-untangle: $*"
}

_gu_err() {
    printf '%s\n' "git-untangle: error: $*" >&2
}

_gu_have() {
    command -v "$1" >/dev/null 2>&1
}

_gu_usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Install the latest git-untangle release from GitHub for this OS and architecture.

Options:
  --version <tag>       Install a specific release tag (e.g. v0.1.0)
  --install-dir <dir>   Target directory for binaries (default: ~/.local/bin)
  --repo <owner/repo>   GitHub repository (default: SimiaCryptus/git-untangle)
  --skip-verify         Skip SHA-256 checksum verification
  -h, --help            Show this help message

Environment variables:
  GIT_UNTANGLE_VERSION
  GIT_UNTANGLE_INSTALL_DIR
  GIT_UNTANGLE_REPO
  GIT_UNTANGLE_SKIP_VERIFY
  GITHUB_TOKEN
EOF
}

_gu_detect_target() {
    _gu_os="$(uname -s 2>/dev/null)" || return 1
    _gu_arch="$(uname -m 2>/dev/null)" || return 1

    # Detect Apple Silicon running under Rosetta 2
    if [ "$_gu_os" = "Darwin" ] && [ "$_gu_arch" = "x86_64" ]; then
        if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || printf '0')" = "1" ]; then
            _gu_arch="arm64"
        fi
    fi

    case "$_gu_arch" in
        x86_64|amd64)
            _gu_arch_norm="x86_64"
            ;;
        aarch64|arm64)
            _gu_arch_norm="aarch64"
            ;;
        *)
            _gu_err "unsupported architecture: ${_gu_arch} (OS: ${_gu_os})"
            _gu_err "you can build from source with: cargo install --git https://github.com/${_gu_repo}"
            return 1
            ;;
    esac

    case "$_gu_os" in
        Linux)
            _gu_target="${_gu_arch_norm}-unknown-linux-gnu"
            _gu_archive_ext="tar.gz"
            _gu_bin_ext=""
            ;;
        Darwin)
            _gu_target="${_gu_arch_norm}-apple-darwin"
            _gu_archive_ext="tar.gz"
            _gu_bin_ext=""
            ;;
        MINGW*|MSYS*|CYGWIN*)
            if [ "$_gu_arch_norm" != "x86_64" ]; then
                _gu_err "unsupported Windows architecture: ${_gu_arch}"
                return 1
            fi
            _gu_target="x86_64-pc-windows-msvc"
            _gu_archive_ext="zip"
            _gu_bin_ext=".exe"
            ;;
        *)
            _gu_err "unsupported operating system: ${_gu_os}"
            _gu_err "you can build from source with: cargo install --git https://github.com/${_gu_repo}"
            return 1
            ;;
    esac

    return 0
}

_gu_download() {
    _gu_dl_url="$1"
    _gu_dl_out="$2"

    if _gu_have curl; then
        curl -fsSL --retry 3 "$_gu_dl_url" -o "$_gu_dl_out"
    elif _gu_have wget; then
        wget -qO "$_gu_dl_out" "$_gu_dl_url"
    else
        _gu_err "either curl or wget is required to download releases"
        return 1
    fi
}

_gu_resolve_latest_version() {
    _gu_latest_url="https://github.com/${_gu_repo}/releases/latest"
    _gu_tag=""

    # Prefer the web redirect to avoid unauthenticated GitHub API rate limits.
    if _gu_have curl; then
        _gu_effective="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$_gu_latest_url" 2>/dev/null || true)"
        case "$_gu_effective" in
            */releases/tag/*)
                _gu_tag="${_gu_effective##*/releases/tag/}"
                _gu_tag="${_gu_tag%%\?*}"
                _gu_tag="${_gu_tag%%#*}"
                ;;
        esac
    fi

    # Fallback to the GitHub Releases API.
    if [ -z "$_gu_tag" ]; then
        _gu_api_url="https://api.github.com/repos/${_gu_repo}/releases/latest"
        _gu_api_json=""
        if _gu_have curl; then
            if [ -n "${GITHUB_TOKEN:-}" ]; then
                _gu_api_json="$(curl -fsSL -H "Authorization: Bearer ${GITHUB_TOKEN}" -H "Accept: application/vnd.github+json" "$_gu_api_url" 2>/dev/null || true)"
            else
                _gu_api_json="$(curl -fsSL -H "Accept: application/vnd.github+json" "$_gu_api_url" 2>/dev/null || true)"
            fi
        elif _gu_have wget; then
            if [ -n "${GITHUB_TOKEN:-}" ]; then
                _gu_api_json="$(wget -qO- --header="Authorization: Bearer ${GITHUB_TOKEN}" --header="Accept: application/vnd.github+json" "$_gu_api_url" 2>/dev/null || true)"
            else
                _gu_api_json="$(wget -qO- --header="Accept: application/vnd.github+json" "$_gu_api_url" 2>/dev/null || true)"
            fi
        else
            _gu_err "either curl or wget is required"
            return 1
        fi

        _gu_tag="$(printf '%s\n' "$_gu_api_json" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
    fi

    if [ -z "$_gu_tag" ]; then
        _gu_err "could not determine the latest release for ${_gu_repo}"
        _gu_err "verify that a release exists at https://github.com/${_gu_repo}/releases or set GIT_UNTANGLE_VERSION"
        return 1
    fi

    _gu_version="$_gu_tag"
    return 0
}

_gu_sha256() {
    _gu_hash_file="$1"
    if _gu_have sha256sum; then
        sha256sum "$_gu_hash_file" | awk '{print $1}'
    elif _gu_have shasum; then
        shasum -a 256 "$_gu_hash_file" | awk '{print $1}'
    elif _gu_have openssl; then
        openssl dgst -sha256 "$_gu_hash_file" | awk '{print $NF}'
    else
        return 1
    fi
}

_gu_verify_checksum() {
    _gu_archive_path="$1"
    _gu_archive_name="$2"
    _gu_sums_path="$3"

    if [ "$_gu_skip_verify" = "1" ]; then
        return 0
    fi

    if [ ! -f "$_gu_sums_path" ]; then
        _gu_log "warning: SHA256SUMS.txt not available; skipping checksum verification"
        return 0
    fi

    _gu_expected="$(awk -v name="$_gu_archive_name" '$2 == name || $2 == "*" name {print $1; exit}' "$_gu_sums_path")"
    if [ -z "$_gu_expected" ]; then
        _gu_log "warning: ${_gu_archive_name} not listed in SHA256SUMS.txt; skipping checksum verification"
        return 0
    fi

    _gu_actual="$(_gu_sha256 "$_gu_archive_path" 2>/dev/null || true)"
    if [ -z "$_gu_actual" ]; then
        _gu_log "warning: no sha256 tool found (sha256sum/shasum/openssl); skipping checksum verification"
        return 0
    fi

    if [ "$_gu_actual" != "$_gu_expected" ]; then
        _gu_err "SHA-256 checksum mismatch for ${_gu_archive_name}"
        _gu_err "  expected: ${_gu_expected}"
        _gu_err "  actual:   ${_gu_actual}"
        return 1
    fi

    _gu_log "verified SHA-256 checksum"
    return 0
}

_gu_extract() {
    _gu_ext_archive="$1"
    _gu_ext_dest="$2"

    case "$_gu_archive_ext" in
        tar.gz)
            if ! _gu_have tar; then
                _gu_err "tar is required to extract ${_gu_ext_archive}"
                return 1
            fi
            tar -xzf "$_gu_ext_archive" -C "$_gu_ext_dest"
            ;;
        zip)
            if _gu_have unzip; then
                unzip -q "$_gu_ext_archive" -d "$_gu_ext_dest"
            elif _gu_have 7z; then
                7z x -y "-o${_gu_ext_dest}" "$_gu_ext_archive" >/dev/null
            elif _gu_have tar; then
                tar -xf "$_gu_ext_archive" -C "$_gu_ext_dest"
            else
                _gu_err "unzip, 7z, or bsdtar is required to extract ${_gu_ext_archive}"
                return 1
            fi
            ;;
        *)
            _gu_err "unsupported archive format: ${_gu_archive_ext}"
            return 1
            ;;
    esac
}

_gu_cleanup() {
    if [ -n "${_gu_tmpdir:-}" ] && [ -d "${_gu_tmpdir}" ]; then
        rm -rf "$_gu_tmpdir"
    fi
    unset _gu_repo _gu_version _gu_install_dir _gu_skip_verify \
        _gu_os _gu_arch _gu_arch_norm _gu_target _gu_archive_ext _gu_bin_ext \
        _gu_dl_url _gu_dl_out _gu_latest_url _gu_tag _gu_effective \
        _gu_api_url _gu_api_json _gu_hash_file _gu_archive_path _gu_archive_name \
        _gu_sums_path _gu_expected _gu_actual _gu_ext_archive _gu_ext_dest \
        _gu_tmpdir _gu_base_url _gu_stage_name _gu_stage_dir _gu_installed \
        _gu_bin _gu_bin_name _gu_man_dir _gu_man_file _gu_status 2>/dev/null || true
}

git_untangle_install() {
    if [ -n "${ZSH_VERSION:-}" ]; then
        setopt local_options null_glob
    fi

    _gu_repo="${GIT_UNTANGLE_REPO:-SimiaCryptus/git-untangle}"
    _gu_version="${GIT_UNTANGLE_VERSION:-}"
    _gu_install_dir="${GIT_UNTANGLE_INSTALL_DIR:-${XDG_BIN_HOME:-${HOME}/.local/bin}}"
    _gu_skip_verify="${GIT_UNTANGLE_SKIP_VERIFY:-0}"
    _gu_tmpdir=""

    while [ $# -gt 0 ]; do
        case "$1" in
            --version)
                if [ $# -lt 2 ]; then
                    _gu_err "--version requires a value"
                    _gu_cleanup
                    return 1
                fi
                _gu_version="$2"
                shift 2
                ;;
            --install-dir)
                if [ $# -lt 2 ]; then
                    _gu_err "--install-dir requires a value"
                    _gu_cleanup
                    return 1
                fi
                _gu_install_dir="$2"
                shift 2
                ;;
            --repo)
                if [ $# -lt 2 ]; then
                    _gu_err "--repo requires a value"
                    _gu_cleanup
                    return 1
                fi
                _gu_repo="$2"
                shift 2
                ;;
            --skip-verify)
                _gu_skip_verify="1"
                shift
                ;;
            -h|--help)
                _gu_usage
                _gu_cleanup
                return 0
                ;;
            *)
                _gu_err "unknown option: $1 (use --help for usage)"
                _gu_cleanup
                return 1
                ;;
        esac
    done

    if ! _gu_detect_target; then
        _gu_cleanup
        return 1
    fi

    if [ -z "$_gu_version" ]; then
        _gu_log "resolving latest release from ${_gu_repo}..."
        if ! _gu_resolve_latest_version; then
            _gu_cleanup
            return 1
        fi
    else
        case "$_gu_version" in
            v*) ;;
            *) _gu_version="v${_gu_version}" ;;
        esac
    fi

    _gu_stage_name="git-untangle-${_gu_version}-${_gu_target}"
    _gu_archive_name="${_gu_stage_name}.${_gu_archive_ext}"
    _gu_base_url="${GIT_UNTANGLE_DOWNLOAD_BASE_URL:-https://github.com/${_gu_repo}/releases/download/${_gu_version}}"

    _gu_tmpdir="$(mktemp -d 2>/dev/null || mktemp -d -t git-untangle)" || {
        _gu_err "failed to create temporary directory"
        _gu_cleanup
        return 1
    }

    _gu_log "downloading ${_gu_archive_name}..."
    if ! _gu_download "${_gu_base_url}/${_gu_archive_name}" "${_gu_tmpdir}/${_gu_archive_name}"; then
        _gu_err "failed to download ${_gu_base_url}/${_gu_archive_name}"
        _gu_cleanup
        return 1
    fi

    if [ "$_gu_skip_verify" != "1" ]; then
        _gu_download "${_gu_base_url}/SHA256SUMS.txt" "${_gu_tmpdir}/SHA256SUMS.txt" 2>/dev/null || true
        if ! _gu_verify_checksum "${_gu_tmpdir}/${_gu_archive_name}" "$_gu_archive_name" "${_gu_tmpdir}/SHA256SUMS.txt"; then
            _gu_cleanup
            return 1
        fi
    fi

    _gu_log "extracting ${_gu_archive_name}..."
    mkdir -p "${_gu_tmpdir}/extract" || {
        _gu_err "failed to create extraction directory"
        _gu_cleanup
        return 1
    }
    if ! _gu_extract "${_gu_tmpdir}/${_gu_archive_name}" "${_gu_tmpdir}/extract"; then
        _gu_err "failed to extract ${_gu_archive_name}"
        _gu_cleanup
        return 1
    fi

    _gu_stage_dir="${_gu_tmpdir}/extract/${_gu_stage_name}"
    if [ ! -d "$_gu_stage_dir" ]; then
        _gu_stage_dir="${_gu_tmpdir}/extract"
    fi

    if ! mkdir -p "$_gu_install_dir"; then
        _gu_err "failed to create install directory: ${_gu_install_dir}"
        _gu_cleanup
        return 1
    fi

    _gu_installed=""
    for _gu_bin in "${_gu_stage_dir}"/git-*"${_gu_bin_ext}"; do
        if [ ! -f "$_gu_bin" ]; then
            continue
        fi
        _gu_bin_name="${_gu_bin##*/}"
        if _gu_have install; then
            if ! install -m 755 "$_gu_bin" "${_gu_install_dir}/${_gu_bin_name}"; then
                _gu_err "failed to install ${_gu_bin_name} to ${_gu_install_dir}"
                _gu_cleanup
                return 1
            fi
        else
            if ! cp "$_gu_bin" "${_gu_install_dir}/${_gu_bin_name}" || ! chmod 755 "${_gu_install_dir}/${_gu_bin_name}"; then
                _gu_err "failed to install ${_gu_bin_name} to ${_gu_install_dir}"
                _gu_cleanup
                return 1
            fi
        fi
        if [ -z "$_gu_installed" ]; then
            _gu_installed="$_gu_bin_name"
        else
            _gu_installed="${_gu_installed}, ${_gu_bin_name}"
        fi
    done

    if [ -z "$_gu_installed" ]; then
        _gu_err "no git-* binaries found in ${_gu_archive_name}"
        _gu_cleanup
        return 1
    fi

    # Install manpages into user data directory if bundled and writable.
    if [ -d "${_gu_stage_dir}/man" ]; then
        _gu_man_dir="${XDG_DATA_HOME:-${HOME}/.local/share}/man/man1"
        if mkdir -p "$_gu_man_dir" 2>/dev/null; then
            for _gu_man_file in "${_gu_stage_dir}"/man/*.1; do
                if [ -f "$_gu_man_file" ]; then
                    cp "$_gu_man_file" "$_gu_man_dir/" 2>/dev/null || true
                fi
            done
        fi
    fi

    _gu_log "installed ${_gu_version} (${_gu_installed}) to ${_gu_install_dir}"

    case ":${PATH}:" in
        *":${_gu_install_dir}:"*)
            ;;
        *)
            # Export PATH so sourcing this script makes the binaries available immediately.
            PATH="${_gu_install_dir}:${PATH}"
            export PATH
            _gu_log ""
            _gu_log "${_gu_install_dir} is not in your shell's default PATH."
            _gu_log "Add the following line to your shell profile (~/.bashrc, ~/.zshrc, or ~/.profile):"
            _gu_log "  export PATH=\"${_gu_install_dir}:\$PATH\""
            ;;
    esac

    _gu_cleanup
    return 0
}

git_untangle_install "$@"
