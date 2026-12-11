/// # Safety
/// Call only before the binary starts threads or children.
pub(super) unsafe fn take() -> [Option<String>; 2] {
    let primary = std::env::var("GEMINI_API_KEY").ok();
    let fallback = std::env::var("GEMINI_API_KEY_FALLBACK").ok();
    unsafe {
        std::env::remove_var("GEMINI_API_KEY");
        std::env::remove_var("GEMINI_API_KEY_FALLBACK");
    }
    [primary, fallback]
}
