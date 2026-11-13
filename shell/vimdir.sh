# Source from bash or zsh after installing the binary with cargo install --path .
# VIMDIR_BIN may point to a development binary instead (use an absolute path).
vimdir() {
    local vimdir_handoff vimdir_result vimdir_destination
    vimdir_handoff=$(mktemp "${TMPDIR:-/tmp}/vimdir-cwd.XXXXXXXXXX") || return
    command "${VIMDIR_BIN:-vimdir}" --cwd-file "$vimdir_handoff" "$@"
    vimdir_result=$?
    if [ "$vimdir_result" -eq 0 ] && [ -s "$vimdir_handoff" ]; then
        IFS= read -r -d '' vimdir_destination < "$vimdir_handoff"
        builtin cd -- "$vimdir_destination" || vimdir_result=$?
    fi
    rm -f -- "$vimdir_handoff"
    return "$vimdir_result"
}
