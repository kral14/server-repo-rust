#!/bin/sh
# MasterDeploy Fake SSH Executable Fixture for POSIX / Linux environments
set -e

KEY_FOUND=0
CMD=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        -i)
            if [ -f "$2" ]; then
                KEY_FOUND=1
            fi
            shift 2
            ;;
        *)
            CMD="$1"
            shift
            ;;
    esac
done

if [ "$CMD" = "command_silent_wait" ]; then
    # Silent process: writes 0 bytes to both stdout and stderr and sleeps
    sleep 30
    exit 0
fi

if [ "$CMD" = "command_stdout_closed_stderr_burst" ]; then
    # stdout closes immediately, stderr writes 50 lines
    exec 1>&- # Close stdout
    i=1
    while [ "$i" -le 50 ]; do
        echo "[STDERR BURST LINE $i]" >&2
        i=$((i + 1))
    done
    sleep 1
    exit 0
fi

if [ "$CMD" = "command_stderr_closed_stdout_burst" ]; then
    # stderr closes immediately, stdout writes 50 lines
    exec 2>&- # Close stderr
    i=1
    while [ "$i" -le 50 ]; do
        echo "[STDOUT BURST LINE $i]"
        i=$((i + 1))
    done
    sleep 1
    exit 0
fi

if [ "$CMD" = "command_stdout_then_wait" ]; then
    echo "[FAKE SSH] Initial line before close"
    exec 1>&- # Close stdout
    sleep 30
    exit 0
fi

if [ "$CMD" = "command_with_sleep" ]; then
    echo "[FAKE SSH] Streaming log before sleep..."
    sleep 6
    echo "[FAKE SSH] Finished sleep."
    exit 0
fi

if [ "$KEY_FOUND" -eq 1 ]; then
    echo "[FAKE SSH] Key verified successfully."
    echo "[FAKE SSH] Command executed on remote target."
    exit 0
else
    echo "[FAKE SSH ERROR] Key file missing or invalid." >&2
    exit 1
fi
