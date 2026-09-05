//! The linker-section registries walk on the host too: this is the
//! proof that the Mach-O section spelling and ld64's section bounds
//! symbols agree with each other.

crate::command!("host-test-probe", "host-test-probe: exists only to be found", |_| {});

#[test]
fn a_registered_command_is_found_by_the_section_walk() {
    let found = crate::cmd::registry().iter().any(|c| c.name == "host-test-probe");
    assert!(found, "command section walk found nothing on the host");
}
