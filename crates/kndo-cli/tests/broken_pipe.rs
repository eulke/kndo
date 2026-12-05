#![cfg(test)]

use std::io::Read;
use std::process::{Command, Stdio};

#[test]
fn cli_exits_cleanly_on_stdout_broken_pipe() {
    let bin = env!("CARGO_BIN_EXE_kndo");
    let mut child = Command::new(bin)
        .arg("packs")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kndo packs");

    // Read a single byte then close the read end immediately to trigger EPIPE
    // in the child process (matching `kndo packs | grep -q nextjs`).
    let mut stdout = child.stdout.take().expect("stdout pipe");
    let mut buf = [0u8; 1];
    let n = stdout.read(&mut buf).expect("read first byte");
    assert_eq!(n, 1);
    drop(stdout);

    let output = child.wait_with_output().expect("wait kndo packs");
    assert!(
        output.status.success(),
        "expected exit 0 on broken pipe, got {:?}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "expected empty stderr on broken pipe, got: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
