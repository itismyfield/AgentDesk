use super::*;

/// #3344: backstop ceiling for impossible-magnitude session-cumulative terminal
/// usage from NON-codex providers (codex-legacy is gated by provenance, not
/// magnitude — see [`adopt_terminal_result_usage`]). MAINTENANCE RULE: keep
/// strictly above the largest registry context window (1_000_000) so it never
/// rejects honest per-call usage.
const MAX_PLAUSIBLE_PER_CALL_CONTEXT_TOKENS: u64 = 2_000_000;

/// #3344: adopt a terminal `result` frame's nested `usage` into `state`'s
/// per-call accumulators with provenance + magnitude gating.
///
/// Provenance gate (primary): the codex legacy wrapper's `emit_success_result`
/// ALWAYS stamps top-level `input_tokens`/`output_tokens` (some clients emit a nested
/// `usage` only), so that marker identifies codex-legacy, whose terminal
/// accounting is session-cumulative. Its nested `usage` is NEVER adopted — even
/// small/early values — because honest-unknown CTW beats a sometimes-right
/// number that drifts into a misleading clamped 100%; codex per-call occupancy
/// flows from session `token_count` records (#3331). Magnitude gate (backstop):
/// non-codex providers adopt unchanged unless input+cache clears
/// [`MAX_PLAUSIBLE_PER_CALL_CONTEXT_TOKENS`]. Suppression leaves accumulators
/// untouched → honest "unknown". Claude never reaches this path
/// (`saw_per_message_usage` is set on its per-message `usage` frames).
pub fn adopt_terminal_result_usage(frame: &Value, state: &mut StreamLineState) {
    // Provenance: top-level token fields mark the codex legacy wrapper, whose
    // terminal usage is known-cumulative — suppress always.
    let is_codex_legacy_frame =
        frame.get("input_tokens").is_some() || frame.get("output_tokens").is_some();
    if state.saw_per_message_usage || is_codex_legacy_frame {
        return;
    }
    let Some(usage) = frame.get("usage") else {
        return;
    };
    let read = |key: &str| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    let (input, cache_read, cache_create, output) = (
        read("input_tokens"),
        read("cache_read_input_tokens"),
        read("cache_creation_input_tokens"),
        read("output_tokens"),
    );
    let occupancy = input
        .saturating_add(cache_read)
        .saturating_add(cache_create);
    if occupancy <= MAX_PLAUSIBLE_PER_CALL_CONTEXT_TOKENS {
        state.accum_input_tokens = input;
        state.accum_cache_read_tokens = cache_read;
        state.accum_cache_create_tokens = cache_create;
        state.accum_output_tokens = output;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adopted(frame: Value) -> (u64, u64, u64) {
        let mut state = StreamLineState::new();
        adopt_terminal_result_usage(&frame, &mut state);
        (
            state.accum_input_tokens,
            state.accum_cache_read_tokens,
            state.accum_output_tokens,
        )
    }

    #[test]
    fn a_codex_wrapper_result_usage_is_never_adopted() {
        let mut frame = serde_json::json!({
            "type": "result", "input_tokens": 8_325_687, "output_tokens": 41_600,
            "usage": {"input_tokens": 500_000, "cache_read_input_tokens": 600, "output_tokens": 50}
        });
        assert_eq!(adopted(frame.clone()), (0, 0, 0));
        let top = frame.as_object_mut().unwrap();
        top.remove("input_tokens");
        top.remove("output_tokens");
        assert_eq!(adopted(frame), (500_000, 600, 50));
    }

    #[test]
    fn an_impossible_result_usage_is_never_adopted() {
        let usage = |input: u64| {
            serde_json::json!({"type": "result", "usage": {
                "input_tokens": input, "cache_read_input_tokens": 1_000_000, "output_tokens": 256
            }})
        };
        assert_eq!(adopted(usage(3_000_000)), (0, 0, 0));
        assert_eq!(adopted(usage(1_000_000)), (1_000_000, 1_000_000, 256));
    }
}
