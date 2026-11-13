# Source from bash or zsh after installing the binary with cargo install --path .
# MDIR_BIN may point to a development binary instead (use an absolute path).
mdir() {
    local mdir_handoff mdir_result mdir_destination
    mdir_handoff=$(mktemp "${TMPDIR:-/tmp}/mdir-cwd.XXXXXXXXXX") || return
    command "${MDIR_BIN:-mdir}" --cwd-file "$mdir_handoff" "$@"
    mdir_result=$?
    if [ "$mdir_result" -eq 0 ] && [ -s "$mdir_handoff" ]; then
        IFS= read -r -d '' mdir_destination < "$mdir_handoff"
        builtin cd -- "$mdir_destination" || mdir_result=$?
    fi
    rm -f -- "$mdir_handoff"
    return "$mdir_result"
}
