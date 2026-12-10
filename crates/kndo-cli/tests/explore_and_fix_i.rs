#![cfg(test)]

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_kndo")
}

fn run_kndo(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("SURCO_GLYPHS")
        .env("TERM", "xterm-256color");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("run kndo")
}

fn create_fixable_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    fs::write(
        root.join("package.json"),
        r#"{
  "name": "fix-demo",
  "version": "1.0.0",
  "private": true,
  "main": "src/main.ts",
  "dependencies": {
    "chalk": "^5.0.0",
    "left-pad": "^1.3.0"
  }
}
"#,
    )
    .expect("write package.json");

    fs::create_dir_all(root.join("src")).expect("mkdir src");

    fs::write(
        root.join("src/main.ts"),
        r#"import chalk from "chalk";
import { roundCents } from "./calc";

export function run(): string {
  return chalk.green(String(roundCents(1.5)));
}
"#,
    )
    .expect("write main.ts");

    fs::write(
        root.join("src/calc.ts"),
        r#"// Internal helper
export function roundCents(n: number): number {
  return Math.round(n * 100) / 100;
}

export function unusedHelper(): number {
  return 42;
}

export function secondUnused(): number {
  return 7;
}
"#,
    )
    .expect("write calc.ts");

    fs::write(
        root.join("src/orphan.ts"),
        r#"export function deadFn(): number {
  return 99;
}
"#,
    )
    .expect("write orphan.ts");

    dir
}

#[test]
fn fix_interactive_non_tty_exits_2_without_modifying_disk() {
    let dir = create_fixable_repo();
    let root = dir.path();
    let before_calc = fs::read_to_string(root.join("src/calc.ts")).expect("read calc");

    let out = run_kndo(root, &["fix", ".", "-i"], &[]);
    assert_eq!(out.status.code(), Some(2), "expected exit 2 on non-TTY -i");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("interactive terminal"),
        "expected interactive terminal error, got: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/calc.ts")).expect("read calc after"),
        before_calc
    );
    assert!(root.join("src/orphan.ts").exists());
}

#[test]
fn fix_interactive_clean_repo_exits_0_without_tty() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("package.json"),
        r#"{"name": "clean-repo", "private": true, "main": "src/main.ts"}"#,
    )
    .expect("write package.json");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(
        root.join("src/main.ts"),
        "export function main(): number { return 1; }\n",
    )
    .expect("write main.ts");

    let out = run_kndo(root, &["fix", ".", "-i"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "clean repo `fix -i` should exit 0 without TTY: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn fix_flags_unsafe_dry_run_no_delete_files_and_formats() {
    let dir = create_fixable_repo();
    let root = dir.path();

    // `--unsafe --dry-run` previews unsafe manifest removal (`JSON valid`) without modifying disk
    let dry_unsafe = run_kndo(
        root,
        &["fix", ".", "--unsafe", "--dry-run", "--color", "never"],
        &[("COLUMNS", "140"), ("LC_ALL", "en_US.UTF-8")],
    );
    assert!(dry_unsafe.status.success());
    let dry_text = String::from_utf8_lossy(&dry_unsafe.stdout);
    let dry_said = dry_text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        dry_said.contains("dry run · 4 fixes (1 unsafe) in 3 files · nothing written"),
        "{dry_text}"
    );
    assert!(
        dry_said.contains("1 manifest edit is JSON valid"),
        "{dry_text}"
    );
    assert!(
        dry_text.contains("remove · 1 unused-dependency · unsafe"),
        "{dry_text}"
    );
    assert!(
        fs::read_to_string(root.join("package.json"))
            .expect("read pkg")
            .contains("left-pad")
    );

    // `--format markdown` and `--format html`
    for fmt in ["markdown", "html"] {
        let out = run_kndo(root, &["fix", ".", "--dry-run", "--format", fmt], &[]);
        assert!(out.status.success(), "fix --format {fmt} failed");
        let s = String::from_utf8_lossy(&out.stdout);
        assert!(s.contains("remove · 3 unused"), "{fmt}: {s}");
    }

    // `--no-delete-files` keeps `src/orphan.ts` on disk while still applying safe symbol fixes
    let no_del = run_kndo(
        root,
        &["fix", ".", "--no-delete-files", "--color", "never"],
        &[("LC_ALL", "en_US.UTF-8")],
    );
    assert!(no_del.status.success());
    let no_del_text = String::from_utf8_lossy(&no_del.stdout);
    assert!(
        no_del_text.contains("2 fixes written in 1 file"),
        "{no_del_text}"
    );
    assert!(
        no_del_text.contains("see the 1 unsafe fix left out"),
        "{no_del_text}"
    );
    assert!(
        no_del_text.contains("kndo fix --unsafe --dry-run"),
        "{no_del_text}"
    );
    assert!(root.join("src/orphan.ts").exists());

    // `--format json` preserves exact FixOutcome schema
    let json_out = run_kndo(root, &["fix", ".", "--dry-run", "--format", "json"], &[]);
    assert!(json_out.status.success());
    let val: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("valid FixOutcome JSON");
    assert!(val.get("dry_run").is_some());
    assert!(val.get("applied").is_some());
    assert!(val.get("skipped").is_some());
    assert!(val.get("files_modified").is_some());
    assert!(val.get("files_deleted").is_some());
    assert!(val.get("unified_diff").is_some());
}

#[test]
fn explore_non_tty_and_json_exit_2_and_help_lists_explore() {
    let dir = create_fixable_repo();
    let root = dir.path();

    // `kndo explore .` without interactive TTY exits 2 cleanly with empty stdout
    let non_tty = run_kndo(root, &["explore", "."], &[]);
    assert_eq!(non_tty.status.code(), Some(2));
    assert!(non_tty.stdout.is_empty());
    assert!(!non_tty.stderr.is_empty());

    // `kndo explore . --format json` exits 2
    let json_err = run_kndo(root, &["explore", ".", "--format", "json"], &[]);
    assert_eq!(json_err.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&json_err.stderr);
    assert!(
        stderr.contains("does not support `--format json`"),
        "{stderr}"
    );

    // `kndo --help` lists `kndo explore [path]` under `explore`
    let help = run_kndo(root, &["--help", "--color", "never"], &[]);
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("kndo explore [path]"), "{help_text}");

    // `kndo --help --format json` includes `"explore"`
    let help_json = run_kndo(root, &["--help", "--format", "json"], &[]);
    assert!(help_json.status.success());
    let help_val: serde_json::Value = serde_json::from_slice(&help_json.stdout).expect("help json");
    let cmds = help_val["commands"].as_array().expect("commands array");
    assert!(cmds.iter().any(|c| c.as_str() == Some("explore")));

    // `kndo explore --help` shows Clap help for `explore`
    let sub_help = run_kndo(root, &["explore", "--help", "--color", "never"], &[]);
    assert!(sub_help.status.success());
    let sub_text = String::from_utf8_lossy(&sub_help.stdout);
    assert!(sub_text.contains("[PATH]"), "{sub_text}");
}

#[cfg(unix)]
fn run_in_pty(
    cwd: &Path,
    args: &[&str],
    cols: u16,
    rows: u16,
    steps: &[(&str, &[u8])],
) -> (i32, Vec<u8>) {
    let steps_spec: Vec<String> = steps
        .iter()
        .map(|(marker, bytes)| {
            let m_hex: String = marker
                .as_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let b_hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            format!("{m_hex}:{b_hex}")
        })
        .collect();

    let py = r#"
import fcntl, os, pty, select, signal, struct, subprocess, sys, termios, time

exe = sys.argv[1]
cwd = sys.argv[2]
cols = int(sys.argv[3])
rows = int(sys.argv[4])
steps_raw = sys.argv[5].split(",") if sys.argv[5] else []
cmd_args = sys.argv[6:]

steps = []
for s in steps_raw:
    m_hex, b_hex = s.split(":", 1)
    steps.append((bytes.fromhex(m_hex), bytes.fromhex(b_hex), False))

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["LC_ALL"] = "en_US.UTF-8"

def child_setup():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

proc = subprocess.Popen(
    [exe] + cmd_args,
    cwd=cwd,
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    preexec_fn=child_setup,
    close_fds=True,
)
os.close(slave)
os.set_blocking(master, False)

buf = bytearray()
search_from = 0
next_step = 0

def drain():
    global next_step, search_from
    while True:
        try:
            data = os.read(master, 4096)
        except (BlockingIOError, OSError):
            break
        if not data:
            break
        buf.extend(data)
    while next_step < len(steps):
        marker, payload, sent = steps[next_step]
        if sent:
            next_step += 1
            continue
        if not marker:
            os.write(master, payload)
            steps[next_step] = (marker, payload, True)
            next_step += 1
        else:
            pos = buf.find(marker, search_from)
            if pos == -1:
                break
            sync_end = buf.find(b"\x1b[?2026l", pos)
            if sync_end == -1:
                # Fallback for non-sync writers: wait briefly after marker
                time.sleep(0.03)
                search_from = pos + len(marker)
            else:
                search_from = sync_end + 8
            os.write(master, payload)
            steps[next_step] = (marker, payload, True)
            next_step += 1

deadline = time.monotonic() + 15.0
exit_code = None
while time.monotonic() < deadline:
    r, _, _ = select.select([master], [], [], 0.05)
    if r:
        drain()
    pid, status = os.waitpid(proc.pid, os.WNOHANG | os.WUNTRACED)
    if pid != 0:
        if os.WIFSTOPPED(status):
            os.kill(proc.pid, signal.SIGCONT)
            continue
        if os.WIFEXITED(status):
            exit_code = os.WEXITSTATUS(status)
            break
        if os.WIFSIGNALED(status):
            exit_code = 128 + os.WTERMSIG(status)
            break

drain()
os.close(master)
sys.stdout.buffer.write(buf)
if exit_code is None:
    proc.kill()
    proc.wait()
    sys.exit(99)

sys.exit(exit_code)
"#;

    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(bin())
        .arg(cwd)
        .arg(cols.to_string())
        .arg(rows.to_string())
        .arg(steps_spec.join(","))
        .args(args)
        .output()
        .expect("spawn python3 pty helper");
    (out.status.code().unwrap_or(-1), out.stdout)
}

#[cfg(unix)]
#[test]
fn pty_kndo_fix_interactive_applies_y_and_stops_on_q() {
    let dir = create_fixable_repo();
    let root = dir.path();

    let (code, raw) = run_in_pty(
        root,
        &["fix", ".", "-i", "--no-delete-files"],
        100,
        28,
        &[("fix 1 of ", b"y"), ("fix 2 of ", b"q")],
    );
    assert_eq!(
        code,
        0,
        "pty fix -i failed; output={}",
        String::from_utf8_lossy(&raw)
    );
    let out = String::from_utf8_lossy(&raw);
    assert!(out.contains("needs you"), "{out}");
    assert!(
        out.contains("function `secondUnused` is never used"),
        "{out}"
    );
    assert!(
        out.contains(
            "the file parses with 0 syntax errors after the edit (tree-sitter-typescript)"
        ),
        "{out}"
    );
    assert!(out.contains("leave it and go to fix 2 of 2"), "{out}");
    assert!(out.contains("1 fix written in 1 file"), "{out}");
    assert!(out.contains("skipped by you · 1 fix"), "{out}");
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_enters_alt_screen_and_restores_on_q() {
    let dir = create_fixable_repo();
    let root = dir.path();

    let (code, raw) = run_in_pty(root, &["explore", "."], 120, 36, &[("explore", b"q")]);
    assert_eq!(
        code,
        0,
        "pty explore failed; output={}",
        String::from_utf8_lossy(&raw)
    );
    let out = String::from_utf8_lossy(&raw);
    assert!(out.contains("\x1b[?1049h"), "missing alt-screen enter");
    assert!(out.contains("\x1b[?1049l"), "missing alt-screen leave");
    assert!(out.contains("\x1b[?25h"), "missing show-cursor restore");
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_ctrl_c_exits_2_and_restores_terminal() {
    let dir = create_fixable_repo();
    let root = dir.path();

    let (code, raw) = run_in_pty(root, &["explore", "."], 120, 36, &[("explore", b"\x03")]);
    assert_eq!(
        code,
        2,
        "pty explore Ctrl-C should exit 2; output={}",
        String::from_utf8_lossy(&raw)
    );
    let out = String::from_utf8_lossy(&raw);
    assert!(out.contains("\x1b[?1049h"), "missing alt-screen enter");
    assert!(out.contains("\x1b[?1049l"), "missing alt-screen leave");
    assert!(out.contains("\x1b[?25h"), "missing show-cursor restore");
    assert!(
        out.contains("interactive exploration interrupted"),
        "missing interrupt message: {out}"
    );
}

#[cfg(unix)]
#[test]
fn pty_kndo_fix_interactive_unsafe_a_then_q_applies_trailing_safe() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("package.json"),
        r#"{
  "name": "aq-demo",
  "version": "1.0.0",
  "private": true,
  "main": "src/main.ts",
  "dependencies": {
    "left-pad": "^1.3.0"
  }
}
"#,
    )
    .expect("write package.json");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(
        root.join("src/main.ts"),
        r#"import { publicCaller } from "./keep";
export function run(): number {
  return publicCaller();
}
"#,
    )
    .expect("write main.ts");
    fs::write(
        root.join("src/keep.ts"),
        r#"export function onlyInternal(): number {
  return 7;
}
export function publicCaller(): number {
  return onlyInternal() + 1;
}
"#,
    )
    .expect("write keep.ts");
    fs::write(
        root.join("src/dead.ts"),
        r#"export function neverCalled(): number {
  return 99;
}
"#,
    )
    .expect("write dead.ts");

    let (code, raw) = run_in_pty(
        root,
        &["fix", ".", "-i", "--unsafe"],
        100,
        28,
        &[("fix 1 of 3", b"a"), ("fix 2 of 3", b"q")],
    );
    let out = String::from_utf8_lossy(&raw);
    assert_eq!(code, 0, "pty fix -i --unsafe a+q failed; output={out}");
    assert!(
        !root.join("src/dead.ts").exists(),
        "expected first Safe fix (delete src/dead.ts) to be applied"
    );
    let keep_after = fs::read_to_string(root.join("src/keep.ts")).expect("read keep.ts");
    assert!(
        !keep_after.contains("export function onlyInternal"),
        "expected trailing Safe fix (unexport onlyInternal) to be applied; keep.ts={keep_after}"
    );
    let pkg_after = fs::read_to_string(root.join("package.json")).expect("read package.json");
    assert!(
        pkg_after.contains("left-pad"),
        "expected Unsafe fix on package.json to be skipped on `q`; package.json={pkg_after}"
    );
    assert!(out.contains("2 fixes written in 2 files"), "{out}");
    assert!(out.contains("skipped by you · 1 fix"), "{out}");
    assert!(out.contains("package.json"), "{out}");
}

#[test]
fn fix_dry_run_says_each_manifest_edit_stays_valid_at_80_columns() {
    // The verification line wraps at 80 columns, so read it as words.
    let said = |stdout: &[u8]| {
        String::from_utf8_lossy(stdout)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };

    // npm `package.json` -> `JSON valid` at COLUMNS=80
    let npm_dir = create_fixable_repo();
    let npm_out = run_kndo(
        npm_dir.path(),
        &["fix", ".", "--unsafe", "--dry-run", "--color", "never"],
        &[("COLUMNS", "80")],
    );
    assert!(npm_out.status.success());
    let npm_said = said(&npm_out.stdout);
    assert!(
        npm_said.contains("1 manifest edit is JSON valid"),
        "expected JSON valid at 80 cols: {npm_said}"
    );
    assert!(
        npm_said.contains("package.json dependency `left-pad`"),
        "expected the manifest fix named: {npm_said}"
    );

    // Cargo `Cargo.toml` -> `TOML valid` at COLUMNS=80
    let cargo_dir = TempDir::new().expect("tempdir");
    let cargo_root = cargo_dir.path();
    fs::write(
        cargo_root.join("Cargo.toml"),
        r#"[package]
name = "toml-col80-demo"
version = "0.1.0"
edition = "2021"

[dependencies]
unused_crate = "0.1.0"
"#,
    )
    .expect("write Cargo.toml");
    fs::create_dir_all(cargo_root.join("src")).expect("mkdir src");
    fs::write(cargo_root.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");

    let cargo_out = run_kndo(
        cargo_root,
        &["fix", ".", "--unsafe", "--dry-run", "--color", "never"],
        &[("COLUMNS", "80")],
    );
    assert!(cargo_out.status.success());
    let cargo_said = said(&cargo_out.stdout);
    assert!(
        cargo_said.contains("the manifest edit is TOML valid"),
        "expected TOML valid at 80 cols: {cargo_said}"
    );
    assert!(
        cargo_said.contains("Cargo.toml dependency `unused_crate`"),
        "expected the manifest fix named: {cargo_said}"
    );
}

#[cfg(unix)]
#[test]
fn pty_closed_master_before_fix_i_exits_without_spinning() {
    let dir = create_fixable_repo();
    let root = dir.path();

    let py = r#"
import os, pty, subprocess, sys
exe, cwd = sys.argv[1], sys.argv[2]
master, slave = pty.openpty()
proc = subprocess.Popen(
    [exe, "fix", ".", "-i"],
    cwd=cwd,
    stdin=slave,
    stdout=slave,
    stderr=subprocess.PIPE,
    start_new_session=True,
    close_fds=True,
)
os.close(slave)
os.close(master)
rc = proc.wait(timeout=5.0)
sys.exit(0 if rc != 0 else 1)
"#;

    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(bin())
        .arg(root)
        .output()
        .expect("spawn closed-pty helper");
    assert!(
        out.status.success(),
        "closed-pty `fix -i` hung or returned 0: status={:?}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn assert_mid_session_closed_pty_exits_promptly(cwd: &Path, args: &[&str], label: &str) {
    let py = r#"
import fcntl, os, pty, select, signal, struct, subprocess, sys, termios, time

exe, cwd, label = sys.argv[1], sys.argv[2], sys.argv[3]
cmd_args = sys.argv[4:]

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 100, 0, 0))
env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["LC_ALL"] = "en_US.UTF-8"

def child_setup():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    # Closing the master hangs up the session. With SIGHUP at its default the kernel
    # kills kndo before its closed-PTY guard runs, and an inherited SIG_IGN would make
    # the outcome depend on the caller. Ignore it so the test exercises kndo's guard.
    signal.signal(signal.SIGHUP, signal.SIG_IGN)

proc = subprocess.Popen(
    [exe] + cmd_args,
    cwd=cwd,
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    preexec_fn=child_setup,
    close_fds=True,
)
os.close(slave)
os.set_blocking(master, False)

buf = bytearray()
deadline = time.monotonic() + 10.0
rendered = False
while time.monotonic() < deadline:
    r, _, _ = select.select([master], [], [], 0.05)
    if r:
        while True:
            try:
                chunk = os.read(master, 4096)
            except (BlockingIOError, OSError):
                break
            if not chunk:
                break
            buf.extend(chunk)
        if b"\x1b[?2026l" in buf:
            rendered = True
            break
    if proc.poll() is not None:
        break

if not rendered:
    os.close(master)
    proc.kill()
    proc.wait()
    sys.stderr.write(f"{label}: never saw sync end marker \\x1b[?2026l; bytes={len(buf)}\n")
    sys.exit(2)

# Let child enter blocking poll_event / held_sync before closing master_fd.
time.sleep(0.05)
t0 = time.monotonic()
os.close(master)
try:
    rc = proc.wait(timeout=3.0)
except subprocess.TimeoutExpired:
    proc.kill()
    proc.wait()
    sys.stderr.write(f"{label}: hung/spun >3s after mid-session PTY close\n")
    sys.exit(3)

elapsed = time.monotonic() - t0
if rc == 0:
    sys.stderr.write(f"{label}: unexpected zero exit rc=0 after PTY close\n")
    sys.exit(4)
if rc < 0 or rc == 101:
    sys.stderr.write(f"{label}: panicked/aborted on closed PTY stderr (rc={rc})\n")
    sys.exit(5)
print(f"{label}: rc={rc} elapsed={elapsed:.3f}s")
"#;

    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(bin())
        .arg(cwd)
        .arg(label)
        .args(args)
        .output()
        .expect("spawn mid-session closed-pty helper");
    assert!(
        out.status.success(),
        "mid-session closed-pty `{label}` failed: status={:?}, stdout={}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn pty_mid_poll_closed_master_exits_promptly_on_fix_i_and_explore() {
    let dir = create_fixable_repo();
    let root = dir.path();

    assert_mid_session_closed_pty_exits_promptly(root, &["fix", ".", "-i"], "kndo fix -i");
    assert_mid_session_closed_pty_exits_promptly(root, &["explore", "."], "kndo explore");
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_repeated_resizes_never_drop_q_or_spin() {
    let dir = create_fixable_repo();
    let root = dir.path();

    let py = r#"
import fcntl, os, pty, select, struct, subprocess, sys, termios, time

exe, cwd = sys.argv[1], sys.argv[2]
cycles = 20

for i in range(cycles):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 14, 40, 0, 0))
    env = os.environ.copy()
    env["TERM"] = "xterm-256color"
    env["LC_ALL"] = "en_US.UTF-8"

    def child_setup():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    proc = subprocess.Popen(
        [exe, "explore", "."],
        cwd=cwd,
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=env,
        preexec_fn=child_setup,
        close_fds=True,
    )
    os.close(slave)
    os.set_blocking(master, False)

    buf = bytearray()
    deadline = time.monotonic() + 10.0
    rendered = False
    while time.monotonic() < deadline:
        r, _, _ = select.select([master], [], [], 0.05)
        if r:
            while True:
                try:
                    chunk = os.read(master, 4096)
                except (BlockingIOError, OSError):
                    break
                if not chunk:
                    break
                buf.extend(chunk)
            if b"\x1b[?2026l" in buf:
                rendered = True
                break
        if proc.poll() is not None:
            break

    if not rendered:
        os.close(master)
        proc.kill()
        proc.wait()
        sys.stderr.write(f"cycle {i}: never saw initial sync end marker; bytes={len(buf)}\n")
        sys.exit(2)

    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 120, 0, 0))
    if i % 2 == 1:
        # Let resize event settle and trigger a second frame before sending 'q'.
        post_from = len(buf)
        settle_deadline = time.monotonic() + 2.0
        while time.monotonic() < settle_deadline:
            r, _, _ = select.select([master], [], [], 0.02)
            if r:
                while True:
                    try:
                        chunk = os.read(master, 4096)
                    except (BlockingIOError, OSError):
                        break
                    if not chunk:
                        break
                    buf.extend(chunk)
                if b"\x1b[?2026l" in buf[post_from:]:
                    break
            if proc.poll() is not None:
                break

    os.write(master, b"q")
    rc = None
    wait_deadline = time.monotonic() + 3.0
    while time.monotonic() < wait_deadline:
        r, _, _ = select.select([master], [], [], 0.02)
        if r:
            while True:
                try:
                    chunk = os.read(master, 65536)
                except (BlockingIOError, OSError):
                    break
                if not chunk:
                    break
                buf.extend(chunk)
        rc = proc.poll()
        if rc is not None:
            break

    if rc is None:
        os.close(master)
        proc.kill()
        proc.wait()
        sys.stderr.write(f"cycle {i}: hung/dropped 'q' after resize (mode={'post-frame' if i % 2 else 'simultaneous'})\n")
        sys.exit(3)

    # Drain remaining output after exit
    while True:
        try:
            chunk = os.read(master, 65536)
        except (BlockingIOError, OSError):
            break
        if not chunk:
            break
        buf.extend(chunk)
    attrs = termios.tcgetattr(master)
    lflag = attrs[3]
    os.close(master)

    if rc != 0:
        sys.stderr.write(f"cycle {i}: expected rc=0, got rc={rc}\n")
        sys.exit(4)
    if b"\x1b[?1049l" not in buf or b"\x1b[?25h" not in buf:
        sys.stderr.write(f"cycle {i}: missing alt-screen leave or show-cursor restore\n")
        sys.exit(5)
    if not ((lflag & termios.ICANON) and (lflag & termios.ECHO)):
        sys.stderr.write(f"cycle {i}: termios not restored\n")
        sys.exit(6)
"#;

    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(bin())
        .arg(root)
        .output()
        .expect("spawn resize pty helper");
    assert!(
        out.status.success(),
        "explore 20x PTY resize test failed: status={:?}, stdout={}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn pty_fix_interactive_rdonly_stdin_closed_with_live_stderr_exits_2_promptly() {
    let dir = create_fixable_repo();
    let root = dir.path();
    let before_calc = fs::read_to_string(root.join("src/calc.ts")).expect("read calc.ts");

    let py = r#"
import fcntl, os, pty, select, struct, subprocess, sys, termios, time

exe, cwd = sys.argv[1], sys.argv[2]

m_in, s_in = pty.openpty()
m_err, s_err = pty.openpty()
fcntl.ioctl(s_in, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 100, 0, 0))
fcntl.ioctl(s_err, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 100, 0, 0))
stdin_ro = os.open(os.ttyname(s_in), os.O_RDONLY)

env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["LC_ALL"] = "en_US.UTF-8"

proc = subprocess.Popen(
    [exe, "fix", ".", "-i"],
    cwd=cwd,
    stdin=stdin_ro,
    stdout=s_err,
    stderr=s_err,
    env=env,
    start_new_session=True,
    close_fds=True,
)
os.close(stdin_ro)
os.close(s_in)
os.close(s_err)
os.set_blocking(m_err, False)

buf = bytearray()
deadline = time.monotonic() + 10.0
rendered = False
while time.monotonic() < deadline:
    r, _, _ = select.select([m_err], [], [], 0.05)
    if r:
        while True:
            try:
                chunk = os.read(m_err, 4096)
            except (BlockingIOError, OSError):
                break
            if not chunk:
                break
            buf.extend(chunk)
        if b"\x1b[?2026l" in buf:
            rendered = True
            break
    if proc.poll() is not None:
        break

if not rendered:
    os.close(m_in)
    os.close(m_err)
    proc.kill()
    proc.wait()
    sys.stderr.write(f"never saw sync end marker \\x1b[?2026l; bytes={len(buf)}\n")
    sys.exit(10)

time.sleep(0.05)
t0 = time.monotonic()
os.close(m_in)
rc = None
close_deadline = t0 + 3.0
while time.monotonic() < close_deadline:
    r, _, _ = select.select([m_err], [], [], 0.02)
    if r:
        while True:
            try:
                chunk = os.read(m_err, 4096)
            except (BlockingIOError, OSError):
                break
            if not chunk:
                break
            buf.extend(chunk)
    rc = proc.poll()
    if rc is not None:
        break

if rc is None:
    os.close(m_err)
    proc.kill()
    proc.wait()
    sys.stderr.write("kndo fix -i hung/spun >3s when O_RDONLY stdin PTY closed with live stderr PTY\n")
    sys.exit(11)

elapsed = time.monotonic() - t0
os.close(m_err)
if rc != 2:
    sys.stderr.write(f"expected rc=2 when O_RDONLY stdin PTY closed, got rc={rc} in {elapsed:.3f}s\n")
    sys.exit(12)
print(f"rdonly_stdin_closed_rc={rc} elapsed={elapsed:.3f}s")
"#;

    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(bin())
        .arg(root)
        .output()
        .expect("spawn rdonly stdin pty helper");
    assert!(
        out.status.success(),
        "O_RDONLY closed-stdin PTY `fix -i` failed: status={:?}, stdout={}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("src/calc.ts")).expect("read calc.ts after"),
        before_calc
    );
    assert!(root.join("src/orphan.ts").exists());
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_osc_st_followed_by_q_and_bel_exits_0_promptly() {
    let dir = create_fixable_repo();
    let root = dir.path();

    let t0 = std::time::Instant::now();
    let (code, raw) = run_in_pty(
        root,
        &["explore", "."],
        120,
        36,
        &[("explore", b"\x1b]11;rgb:1515/1313/1a1a\x1b\\q\x07")],
    );
    let elapsed = t0.elapsed();
    let out = String::from_utf8_lossy(&raw);
    assert_eq!(
        code, 0,
        "pty explore OSC ST+BEL `q` failed (elapsed={elapsed:?}); output={out}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "pty explore OSC ST+BEL `q` took too long ({elapsed:?})"
    );
    assert!(out.contains("\x1b[?1049h"), "missing alt-screen enter");
    assert!(out.contains("\x1b[?1049l"), "missing alt-screen leave");
    assert!(out.contains("\x1b[?25h"), "missing show-cursor restore");
}

/// A repo whose `kndo check` fills every pile of the triage queue: two unused
/// functions with a safe fix (fix now), an unused dependency (review), one
/// unresolved import in two test files (one cause), a test-only function
/// (noted).
#[cfg(unix)]
fn create_triage_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    let files = [
        (
            "package.json",
            r#"{ "name": "triage-demo", "private": true, "workspaces": ["app", "e2e"] }"#,
        ),
        (
            "app/package.json",
            r#"{ "name": "app", "version": "1.0.0", "main": "src/main.ts", "dependencies": { "left-pad": "^1.3.0" } }"#,
        ),
        (
            "app/src/main.ts",
            "import { roundCents } from \"./calc\";\n\nexport function run(): number {\n  return roundCents(1.5);\n}\n",
        ),
        (
            "app/src/calc.ts",
            "export function roundCents(n: number): number {\n  return Math.round(n * 100) / 100;\n}\n\nexport function unusedHelper(): number {\n  return 42;\n}\n\nexport function secondUnused(): number {\n  return 7;\n}\n\nexport function onlyForTests(): number {\n  return 3;\n}\n",
        ),
        (
            "app/src/calc.test.ts",
            "import { onlyForTests } from \"./calc\";\n\ntest(\"only for tests\", () => {\n  expect(onlyForTests()).toBe(3);\n});\n",
        ),
        (
            "e2e/package.json",
            r#"{ "name": "e2e", "version": "1.0.0", "private": true }"#,
        ),
        (
            "e2e/a.test.ts",
            "import { gone } from \"./fixtures\";\n\ntest(\"a\", () => {\n  expect(gone()).toBe(1);\n});\n",
        ),
        (
            "e2e/b.test.ts",
            "import { gone } from \"./fixtures\";\n\ntest(\"b\", () => {\n  expect(gone()).toBe(2);\n});\n",
        ),
    ];
    for (path, text) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write fixture");
    }
    dir
}

/// Every source file under `root`, by path, to show what a session wrote.
#[cfg(unix)]
fn sources(root: &Path) -> std::collections::BTreeMap<String, String> {
    let mut found = std::collections::BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.file_name().is_some_and(|n| n == ".kndo") {
                continue;
            }
            if path.is_dir() {
                dirs.push(path);
            } else {
                let name = path.strip_prefix(root).expect("under root");
                found.insert(
                    name.display().to_string(),
                    fs::read_to_string(&path).expect("read source"),
                );
            }
        }
    }
    found
}

/// Run `kndo explore .` in a pty and press each key once the screen is
/// still. Returns the exit code and the screen as the reader saw it just
/// before each key, so a test reads text, not escape codes.
#[cfg(unix)]
fn explore_in_pty(cwd: &Path, cols: u16, rows: u16, keys: &[&str]) -> (i32, Vec<String>) {
    let keys_hex: Vec<String> = keys
        .iter()
        .map(|k| k.bytes().map(|b| format!("{b:02x}")).collect())
        .collect();
    let py = r#"
import fcntl, os, pty, select, struct, subprocess, sys, termios, time

exe, cwd, cols, rows = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
keys = [bytes.fromhex(k) for k in sys.argv[5].split(",") if k]

master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["LC_ALL"] = "en_US.UTF-8"

def child_setup():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

proc = subprocess.Popen(
    [exe, "explore", "."], cwd=cwd, stdin=slave, stdout=slave, stderr=slave,
    env=env, preexec_fn=child_setup, close_fds=True,
)
os.close(slave)
os.set_blocking(master, False)
END = b"\x1b[?2026l"
buf = bytearray()

def read_until_quiet(quiet):
    deadline = time.monotonic() + quiet
    while time.monotonic() < deadline:
        r, _, _ = select.select([master], [], [], 0.02)
        if not r:
            continue
        try:
            data = os.read(master, 65536)
        except OSError:
            return
        if not data:
            return
        buf.extend(data)
        deadline = time.monotonic() + quiet

def settle(since):
    start = time.monotonic()
    while END not in buf[since:] and time.monotonic() - start < 10 and proc.poll() is None:
        read_until_quiet(0.05)
    read_until_quiet(0.25)

offsets = []
since = 0
for key in keys:
    settle(since)
    offsets.append(len(buf))
    since = len(buf)
    os.write(master, key)

code = None
deadline = time.monotonic() + 15.0
while time.monotonic() < deadline:
    read_until_quiet(0.05)
    code = proc.poll()
    if code is not None:
        break
read_until_quiet(0.05)
os.close(master)
if code is None:
    proc.kill()
    proc.wait()
    code = 99
sys.stderr.write(",".join(str(o) for o in offsets))
sys.stdout.buffer.write(buf)
sys.exit(code)
"#;
    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(bin())
        .arg(cwd)
        .arg(cols.to_string())
        .arg(rows.to_string())
        .arg(keys_hex.join(","))
        .output()
        .expect("spawn python3 pty helper");
    let offsets = String::from_utf8_lossy(&out.stderr).to_string();
    let screens = offsets
        .split(',')
        .filter(|o| !o.is_empty())
        .map(|o| {
            let upto: usize = o.parse().expect("offset");
            replay_screen(cols, rows, &out.stdout[..upto])
        })
        .collect();
    (out.status.code().unwrap_or(-1), screens)
}

#[cfg(unix)]
fn replay_screen(cols: u16, rows: u16, bytes: &[u8]) -> String {
    let w = usize::from(cols.max(1));
    let h = usize::from(rows.max(1));
    let mut grid: Vec<Vec<Option<char>>> = vec![vec![Some(' '); w]; h];
    let mut row = 0usize;
    let mut col = 0usize;

    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    let mut params = String::new();
                    let mut final_byte = None;
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            final_byte = Some(c);
                            break;
                        }
                        params.push(c);
                    }
                    let nums: Vec<usize> = params
                        .trim_start_matches(['?', '>'])
                        .split(';')
                        .map(|p| p.parse::<usize>().unwrap_or(0))
                        .collect();
                    match final_byte {
                        Some('H' | 'f') => {
                            let r = nums.first().copied().unwrap_or(1).max(1);
                            let c = nums.get(1).copied().unwrap_or(1).max(1);
                            row = (r - 1).min(h - 1);
                            col = (c - 1).min(w - 1);
                        }
                        Some('A') => {
                            let n = nums.first().copied().unwrap_or(1).max(1);
                            row = row.saturating_sub(n);
                        }
                        Some('B') => {
                            let n = nums.first().copied().unwrap_or(1).max(1);
                            row = (row + n).min(h - 1);
                        }
                        Some('C') => {
                            let n = nums.first().copied().unwrap_or(1).max(1);
                            col = (col + n).min(w - 1);
                        }
                        Some('D') => {
                            let n = nums.first().copied().unwrap_or(1).max(1);
                            col = col.saturating_sub(n);
                        }
                        Some('J') => {
                            let mode = nums.first().copied().unwrap_or(0);
                            match mode {
                                2 | 3 => {
                                    for r in &mut grid {
                                        r.fill(Some(' '));
                                    }
                                }
                                1 => {
                                    for r in grid.iter_mut().take(row) {
                                        r.fill(Some(' '));
                                    }
                                    for cell in grid[row].iter_mut().take(col + 1) {
                                        *cell = Some(' ');
                                    }
                                }
                                _ => {
                                    for cell in grid[row].iter_mut().skip(col) {
                                        *cell = Some(' ');
                                    }
                                    for r in grid.iter_mut().skip(row + 1) {
                                        r.fill(Some(' '));
                                    }
                                }
                            }
                        }
                        Some('K') => {
                            let mode = nums.first().copied().unwrap_or(0);
                            match mode {
                                2 => grid[row].fill(Some(' ')),
                                1 => {
                                    for cell in grid[row].iter_mut().take(col + 1) {
                                        *cell = Some(' ');
                                    }
                                }
                                _ => {
                                    for cell in grid[row].iter_mut().skip(col) {
                                        *cell = Some(' ');
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\r' => col = 0,
            '\n' => {
                if row + 1 < h {
                    row += 1;
                }
            }
            '\x08' => col = col.saturating_sub(1),
            c if !c.is_control() => {
                let mut buf = [0u8; 4];
                let cw = surco_core::width::cell_width(c.encode_utf8(&mut buf));
                if cw == 0 {
                    continue;
                }
                if col < w {
                    grid[row][col] = Some(c);
                    if cw > 1 && col + 1 < w {
                        grid[row][col + 1] = None;
                    }
                    col = (col + cw).min(w);
                }
            }
            _ => {}
        }
    }

    grid.into_iter()
        .map(|r| {
            let line: String = r.into_iter().flatten().collect();
            line.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where `needle` first shows on `screen`, failing with the screen.
#[cfg(unix)]
fn at(screen: &str, needle: &str) -> usize {
    screen
        .find(needle)
        .unwrap_or_else(|| panic!("no `{needle}` on the screen:\n{screen}"))
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_lists_the_piles_in_order_and_every_view_under_headings() {
    let dir = create_triage_repo();
    let root = dir.path();
    let before = sources(root);

    let (code, screens) = explore_in_pty(root, 120, 40, &["j", "2", "3", "q"]);
    assert_eq!(code, 0, "explore left with {code}");
    let [triage, moved, files, symbols] = screens.as_slice() else {
        panic!("expected four screens, got {screens:?}");
    };

    // The queue: four piles, review first, and more than one row each.
    assert!(triage.contains("kndo › triage-demo › triage"), "{triage}");
    let piles = [
        at(triage, "review · 1"),
        at(triage, "fix now · 2"),
        at(triage, "one cause · 2"),
        at(triage, "noted · 1"),
    ];
    assert!(piles.is_sorted(), "piles out of order:\n{triage}");
    for row in [
        "left-pad",
        "unusedHelper",
        "secondUnused",
        "`./fixtures`  2 test files",
    ] {
        at(triage, row);
    }
    at(triage, "review 1 of 1");
    at(moved, "fix now 1 of 2");

    // Files sit under their directory, symbols under their file.
    assert!(files.contains("› files"), "{files}");
    assert!(at(files, "app/src") < at(files, "calc.ts"), "{files}");
    at(files, "main.ts");
    at(files, "e2e");
    assert!(symbols.contains("› symbols"), "{symbols}");
    let calc = at(symbols, "app/src/calc.ts");
    assert!(calc < at(symbols, "roundCents"), "{symbols}");
    assert!(calc < at(symbols, "unusedHelper"), "{symbols}");

    assert_eq!(sources(root), before, "moving through explore wrote a file");
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_at_80_columns_opens_the_finding_under_its_row() {
    let dir = create_triage_repo();
    let root = dir.path();

    let (code, screens) = explore_in_pty(root, 80, 30, &["/", "unusedHelper\r", "\r", "q"]);
    assert_eq!(code, 0, "explore left with {code}");
    let [_, _, closed, opened] = screens.as_slice() else {
        panic!("expected four screens, got {screens:?}");
    };

    // One pane: the list alone until enter opens the pointed finding.
    assert!(
        !closed.contains("│"),
        "one pane below the side width:\n{closed}"
    );
    assert!(!closed.contains("--> app/src/calc.ts"), "{closed}");
    at(closed, "enter open");
    let row = at(opened, "▸");
    assert!(row < at(opened, "--> app/src/calc.ts:5"), "{opened}");
    assert!(row < at(opened, "export function unusedHelper"), "{opened}");
    at(opened, "enter close");
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_f_writes_the_fix_and_the_queue_updates() {
    let dir = create_triage_repo();
    let root = dir.path();

    let (code, screens) = explore_in_pty(
        root,
        120,
        40,
        &["/", "unusedHelper\r", "f", "y", "\x1b", "q"],
    );
    assert_eq!(code, 0, "explore left with {code}");
    let [_, _, pointed, card, written, unfiltered] = screens.as_slice() else {
        panic!("expected six screens, got {screens:?}");
    };

    at(pointed, "fix now 1 of 1");
    // The card `kndo fix -i` shows, at the foot of the page.
    at(card, "function `unusedHelper` is never used");
    at(card, "the file parses with 0 syntax errors after the edit");
    at(
        written,
        "5 findings left · remove unused function `unusedHelper` · written to app/src/calc.ts",
    );
    at(unfiltered, "fix now · 1");

    let calc = fs::read_to_string(root.join("app/src/calc.ts")).expect("read calc.ts");
    assert!(!calc.contains("unusedHelper"), "{calc}");
    assert!(calc.contains("secondUnused"), "{calc}");
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_s_writes_the_keep_comment_and_the_finding_leaves_the_report() {
    let dir = create_triage_repo();
    let root = dir.path();

    let (code, screens) = explore_in_pty(
        root,
        120,
        40,
        &[
            "/",
            "unusedHelper\r",
            "s",
            "kept for the demo",
            "\r",
            "\x1b",
            "q",
        ],
    );
    assert_eq!(code, 0, "explore left with {code}");
    let [_, _, _, asked, typed, kept, unfiltered] = screens.as_slice() else {
        panic!("expected seven screens, got {screens:?}");
    };

    at(
        asked,
        "kndo writes `// kndo-ignore: unused -- <reason>` above line 5 of app/src/calc.ts",
    );
    at(typed, "│ kept for the demo");
    at(
        kept,
        "kept with `// kndo-ignore: unused -- kept for the demo` above app/src/calc.ts:5",
    );
    at(unfiltered, "fix now · 1");

    let calc = fs::read_to_string(root.join("app/src/calc.ts")).expect("read calc.ts");
    assert!(
        calc.contains(
            "\n// kndo-ignore: unused -- kept for the demo\nexport function unusedHelper(): number {\n"
        ),
        "{calc}"
    );
    let report = run_kndo(root, &["check", ".", "--format", "json"], &[]);
    let report = String::from_utf8_lossy(&report.stdout);
    assert!(!report.contains("unusedHelper"), "{report}");
    assert!(report.contains("secondUnused"), "{report}");
}

#[cfg(unix)]
#[test]
fn pty_kndo_explore_s_with_an_empty_reason_or_esc_writes_nothing() {
    let dir = create_triage_repo();
    let root = dir.path();
    let before = sources(root);

    let (code, screens) = explore_in_pty(
        root,
        120,
        40,
        &["/", "unusedHelper\r", "s", "\r", "s", "why", "\x1b", "q"],
    );
    assert_eq!(code, 0, "explore left with {code}");
    let [.., emptied, _, _, escaped] = screens.as_slice() else {
        panic!("expected eight screens, got {screens:?}");
    };

    at(emptied, "nothing written · a keep needs a reason");
    at(escaped, "nothing written");
    assert!(!escaped.contains("reason:"), "{escaped}");
    assert_eq!(
        sources(root),
        before,
        "a keep without a reason wrote a file"
    );
}
