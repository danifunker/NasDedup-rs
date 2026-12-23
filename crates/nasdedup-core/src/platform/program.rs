//! Running another program and reading what it prints, line by line, with a time
//! limit. The program gets no input, and no window even when a desktop app runs it.
//!
//! Its current folder is one the caller names, never ours, which may be a folder that is
//! scanned: a program that writes where it stands must not write there. On Unix,
//! programs it started itself are ended with it.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// Longer than any path or JSON object has a reason to be.
const LINE_LIMIT: u64 = 1 << 20;

/// Ends the program if it is still running, whatever way we leave.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // The whole group, which a script's own children are in. Its number is not reused while
        // the program itself has not been waited for.
        #[cfg(unix)]
        if matches!(self.0.try_wait(), Ok(None)) {
            // SAFETY: a plain call; the group is one we made.
            unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) };
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run `program` in the folder `at` and hand each line it prints to `line`. An error from
/// `line`, a cancel or the time limit ends the program. Returns its exit code.
pub fn run_lines(
    program: &Path,
    args: &[String],
    at: &Path,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
    line: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<i32> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(at)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let name = program.display();
    let child = command
        .spawn()
        .with_context(|| format!("{name} could not be run"))?;
    let mut child = Running(child);
    let stdout = child.0.stdout.take().expect("stdout is piped");
    // Bounded, so a program that prints faster than we store waits for us.
    let (send, lines) = sync_channel::<std::io::Result<Vec<u8>>>(256);
    std::thread::spawn(move || {
        let mut out = BufReader::new(stdout);
        loop {
            let mut buf = Vec::new();
            let read = (&mut out).take(LINE_LIMIT).read_until(b'\n', &mut buf);
            let next = match read {
                Ok(0) => return,
                Ok(_) => Ok(buf),
                Err(e) => Err(e),
            };
            let failed = next.is_err();
            if send.send(next).is_err() || failed {
                return;
            }
        }
    });
    let deadline = Instant::now() + limit;
    loop {
        if cancelled() {
            bail!("cancelled");
        }
        if Instant::now() >= deadline {
            bail!("{name} did not finish in {} seconds", limit.as_secs());
        }
        match lines.recv_timeout(Duration::from_millis(50)) {
            Ok(bytes) => {
                let bytes = bytes?;
                line(String::from_utf8_lossy(&bytes).trim_end_matches(['\r', '\n']))?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    // It closed its output; give it the rest of its time to end.
    while Instant::now() < deadline && !cancelled() {
        if let Some(status) = child.0.try_wait()? {
            return Ok(status.code().unwrap_or(-1));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    bail!("{name} did not end")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> (&'static Path, Vec<String>) {
        if cfg!(windows) {
            let cmd = Path::new(r"C:\Windows\System32\cmd.exe");
            (cmd, vec!["/c".into(), script.into()])
        } else {
            (Path::new("/bin/sh"), vec!["-c".into(), script.into()])
        }
    }

    fn run(script: &str, limit: Duration) -> (Result<i32>, Vec<String>) {
        let (program, args) = shell(script);
        let mut seen = Vec::new();
        let mut keep = |l: &str| {
            seen.push(l.trim().to_string());
            Ok(())
        };
        let at = std::env::temp_dir();
        let code = run_lines(program, &args, &at, limit, &|| false, &mut keep);
        (code, seen)
    }

    #[test]
    fn lines_and_the_exit_code_come_back() {
        let script = if cfg!(windows) {
            "echo one& echo two& exit 3"
        } else {
            "echo one; echo two; exit 3"
        };
        let (code, seen) = run(script, Duration::from_secs(20));
        assert_eq!(code.unwrap(), 3);
        assert_eq!(seen, ["one", "two"]);
        let missing = Path::new("/no/such/program");
        let at = std::env::temp_dir();
        let none = run_lines(
            missing,
            &[],
            &at,
            Duration::ZERO,
            &|| false,
            &mut |_| Ok(()),
        );
        assert!(none.unwrap_err().to_string().contains("could not be run"));
    }

    // `nasdedup scan .` stands in a scanned folder. What it runs must not.
    #[test]
    fn a_program_does_not_stand_where_we_do() {
        let there = crate::platform::canonical(&std::env::temp_dir()).unwrap();
        let (_, seen) = run(
            if cfg!(windows) { "cd" } else { "pwd -P" },
            Duration::from_secs(20),
        );
        let seen = crate::platform::canonical(Path::new(&seen[0])).unwrap();
        assert_eq!(seen, there);
    }

    // The program is a script, and what hangs is something it started.
    #[cfg(unix)]
    #[test]
    fn what_a_program_started_ends_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("still-here");
        let script = format!("(sleep 1; touch '{}') & wait", mark.display());
        let (code, _) = run(&script, Duration::from_millis(200));
        assert!(code.is_err());
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!mark.exists());
    }

    #[test]
    fn a_program_that_hangs_is_ended() {
        let script = if cfg!(windows) {
            "ping -n 30 127.0.0.1 >nul"
        } else {
            "exec sleep 30"
        };
        let started = Instant::now();
        let (code, _) = run(script, Duration::from_millis(300));
        assert!(code.unwrap_err().to_string().contains("did not finish"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
