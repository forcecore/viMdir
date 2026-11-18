# Source from bash or zsh after installing the binary with cargo install --path .
# VIMDIR_BIN may point to a development binary instead (use an absolute path).

# Bash returns from a function when its foreground command stops. Apply the cwd
# handoff at a later prompt if that command is resumed with fg and then exits.
_vimdir_apply_pending_cwd() {
    local vimdir_status=$? vimdir_handoff vimdir_destination
    local -a vimdir_pending
    for vimdir_handoff in "${_vimdir_pending_cwd[@]}"; do
        [ -e "$vimdir_handoff" ] || continue
        if [ -s "$vimdir_handoff" ]; then
            IFS= read -r -d '' vimdir_destination < "$vimdir_handoff"
            builtin cd -- "$vimdir_destination"
            rm -f -- "$vimdir_handoff"
        elif [ -n "$(jobs -p)" ]; then
            vimdir_pending+=("$vimdir_handoff")
        else
            rm -f -- "$vimdir_handoff"
        fi
    done
    _vimdir_pending_cwd=("${vimdir_pending[@]}")
    return "$vimdir_status"
}

_vimdir_watch_cwd() {
    case $- in *i*) ;; *) return ;; esac
    _vimdir_pending_cwd+=("$1")
    [ -z "${_vimdir_cwd_hook_installed-}" ] || return 0
    if [ -n "${ZSH_VERSION-}" ]; then
        precmd_functions=(_vimdir_apply_pending_cwd "${precmd_functions[@]}")
    else
        case "$(declare -p PROMPT_COMMAND 2>/dev/null)" in
            'declare -a '*) PROMPT_COMMAND=(_vimdir_apply_pending_cwd "${PROMPT_COMMAND[@]}") ;;
            *) PROMPT_COMMAND="_vimdir_apply_pending_cwd${PROMPT_COMMAND:+
$PROMPT_COMMAND}" ;;
        esac
    fi
    _vimdir_cwd_hook_installed=1
}

vimdir() {
    local vimdir_handoff vimdir_result vimdir_destination vimdir_temporary
    vimdir_temporary=$(command "${VIMDIR_BIN:-vimdir}" --print-temp-dir) || return
    vimdir_handoff=$(mktemp "$vimdir_temporary/vimdir-cwd.XXXXXXXXXX") || return
    _vimdir_watch_cwd "$vimdir_handoff"
    command "${VIMDIR_BIN:-vimdir}" --cwd-file "$vimdir_handoff" "$@"
    vimdir_result=$?
    # Leave the handoff for the prompt hook while the Linux SIGTSTP job is stopped.
    if [ "$vimdir_result" -eq 148 ]; then
        return "$vimdir_result"
    fi
    if [ "$vimdir_result" -eq 0 ] && [ -s "$vimdir_handoff" ]; then
        IFS= read -r -d '' vimdir_destination < "$vimdir_handoff"
        builtin cd -- "$vimdir_destination" || vimdir_result=$?
    fi
    rm -f -- "$vimdir_handoff"
    return "$vimdir_result"
}
