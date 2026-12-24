use std::process::Command;

#[test]
fn prints_greeting() {
    let binary = env!("CARGO_BIN_EXE_hardfold");
    let output = Command::new(binary).output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "hello, world\n");
}
