#[used]
#[cfg_attr(
    all(unix, not(target_vendor = "apple")),
    unsafe(link_section = ".init_array")
)]
#[cfg_attr(
    target_vendor = "apple",
    unsafe(link_section = "__DATA,__mod_init_func")
)]
#[cfg_attr(windows, unsafe(link_section = ".CRT$XCU"))]
static TEST_PROCESS_INIT: extern "C" fn() = mark_test_process;

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
}

extern "C" fn mark_test_process() {
    // SAFETY: the platform constructor runs before main and before libtest creates threads.
    unsafe {
        if std::env::var_os("NEXTEST").is_some()
            && std::env::var_os("AGENTDESK_TEST_RUNTIME").is_none()
        {
            std::env::remove_var("AGENTDESK_ROOT_DIR");
        }
        std::env::set_var("AGENTDESK_TEST_RUNTIME", "1");
        atexit(remove_process_runtime_root);
    };
}

extern "C" fn remove_process_runtime_root() {
    let prefix = format!("agentdesk-test-runtime-{}-", std::process::id());
    for entry in std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}
