#![cfg(all(
    any(target_os = "linux", target_os = "android"),
    target_pointer_width = "64"
))]

include!("../examples/syscall_co.rs");

#[test]
fn syscall_co() {
    main();
}
