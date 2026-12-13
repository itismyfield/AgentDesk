if run_check lint "Windows GNU workspace check"; then
(
  export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
  export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
  export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
  if [[ -z "${BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu:-}" ]]; then
    import_lib="$(x86_64-w64-mingw32-gcc -print-file-name=libkernel32.a)"
    include_dir="$(cd "$(dirname "$import_lib")/../include" && pwd -P)"
    test -f "$include_dir/windows.h"
    export BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu="-isystem \"$include_dir\""
  fi
  cargo check --workspace --all-targets --target x86_64-pc-windows-gnu --features adk-base/test-support
)
fi
