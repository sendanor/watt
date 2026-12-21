# Source once from a command that owns its EXIT trap. Each invocation gets
# a private directory, including child tools that honor TMPDIR. Never sweep
# a shared directory by age or name.
watt_scratch() {
    watt_tmp_base=$(CDPATH= cd -- "${TMPDIR:-/tmp}" && pwd -P)
    watt_tmp=$(mktemp -d "$watt_tmp_base/watt-$1.XXXXXXXX")
    trap 'rm -rf "$watt_tmp"' EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
    export TMPDIR="$watt_tmp"
}
