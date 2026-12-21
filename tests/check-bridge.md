# Checking the macOS host ABI

Run `tests/check-bridge` from the repository root. The Mac build runs it before staging the app. It needs Python 3 and Rust, creates temporary compiler metadata and never starts Frostlight.

[Bridge.h](../crates/frostlight-mac/mac/Bridge.h) owns the cross-language declarations and lifetime rules. Keep native functions above the `// Rust callbacks` marker and Rust exports below it. Use plain C prototypes, named parameters, `(void)` for no arguments and `_Noreturn void` for Rust's `!`. The opaque query token passes through C unchanged. Only the Rust reply callback knows its concrete pointee type.

The checker reads the host's literal `unsafe extern "C"` blocks and `#[unsafe(no_mangle)]` C exports in `crates/frostlight-mac/src/host.rs` and `crates/frostlight-mac/src/host/**/*.rs`. It compares names and direction, then asks rustc to type-check each signature against the header. Keep system imports in the checker's libc exclusion list. Macro-generated bindings and conditional compilation are outside its scope.

For a boundary change, update the header and both implementations together. Run the checker, then `cargo build --locked` on macOS with Opus installed. Clang checks native definitions through the import in Host.h and the linker resolves calls. Review pointer ownership, thread affinity and ordering of same-typed arguments manually.
