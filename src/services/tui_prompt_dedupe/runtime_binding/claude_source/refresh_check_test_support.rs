macro_rules! after_path_check {
    () => {
        $crate::services::tui_prompt_dedupe::runtime_binding::claude_source::after_check()
    };
}

pub(in crate::services::tui_prompt_dedupe) use after_path_check;
