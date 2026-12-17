if run_check guards "Retired pipe runtime symbols"; then
    if git grep -nE '(^|[^[:alnum:]_])(TmuxReady|ProcessReady|ProcessSessionRegistry)([^[:alnum:]_]|$)' -- '*.rs'; then
        echo "Retired pipe runtime references found." >&2
        exit 1
    else
        status=$?
        if [ "$status" -ne 1 ]; then
            exit "$status"
        fi
    fi
fi
