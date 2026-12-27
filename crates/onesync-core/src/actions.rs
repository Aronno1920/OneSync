//! Custom actions: command lines run before and after synchronization and on errors.

use crate::vars::expand_command;
use std::collections::HashMap;
use std::process::{Command, Stdio};

/// Start a command line. Returns the exit code when `%wait%` was given.
pub fn run(command: &str, vars: &HashMap<&str, String>) -> std::io::Result<Option<i32>> {
    let (line, wait) = expand_command(command, vars);
    if line.is_empty() {
        return Ok(None);
    }
    let mut cmd = shell(&line);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    if wait {
        return Ok(Some(child.wait()?.code().unwrap_or(-1)));
    }
    // Collect the exit status without blocking, so no zombie remains on Unix.
    std::thread::spawn(move || child.wait());
    Ok(None)
}

#[cfg(windows)]
fn shell(line: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new("cmd");
    // /S with an outer pair of quotes keeps quotes inside the line intact.
    c.raw_arg(format!("/D /S /C \"{line}\"")).creation_flags(CREATE_NO_WINDOW);
    c
}

#[cfg(not(windows))]
fn shell(line: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(line);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_and_reports_the_exit_code() {
        let vars = HashMap::from([("js", "J".to_string())]);
        assert_eq!(run("%wait% exit 3", &vars).unwrap(), Some(3));
        assert_eq!(run("exit 3", &vars).unwrap(), None);
        assert_eq!(run("  ", &vars).unwrap(), None);
    }

    #[test]
    fn quoted_paths_work() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("a b.txt");
        let vars = HashMap::from([("js", "My Job".to_string())]);
        run(&format!("%wait% echo %js%> \"{}\"", out.display()), &vars).unwrap();
        assert_eq!(std::fs::read_to_string(out).unwrap().trim(), "My Job");
    }
}
