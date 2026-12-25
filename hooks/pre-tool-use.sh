# Asks `machine-lock hook` about a command. Without machine-lock, or if it fails, the command passes.

# The PATH of a desktop app may lack the folders into which the installer puts it.
for program in machine-lock "$HOME/.local/bin/machine-lock" \
    "$LOCALAPPDATA/Programs/machine-lock/machine-lock"; do
    if command -v "$program" >/dev/null 2>&1; then
        "$program" hook
        exit 0
    fi
done
# Antigravity takes no silence for an answer. This one leaves everything to its own rules.
if [ "$1" = antigravity ]; then
    echo '{}'
fi
exit 0
