if run_check guards "Retired pipe runtime symbols"; then
    if git grep -nE '(^|[^[:alnum:]_])(TmuxReady|ProcessReady|ProcessSessionRegistry)([^[:alnum:]_]|$)' -- '*.rs' | grep -vE ':[0-9]+:[[:space:]]*//'; then
        echo "Retired pipe runtime references found." >&2
        exit 1
    fi
fi
