//! Variables in folder paths and in custom action command lines.

use crate::error::{Error, Result};
use crate::text;
use chrono::{DateTime, Local};
use std::collections::HashMap;

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "computer".into())
}

/// Expand `<date>`-style, `<desktop>`-style and `%ENVIRONMENT%` variables in a path.
/// An unknown variable is an error, so a typo can never create a stray folder.
pub fn expand_path(path: &str, now: DateTime<Local>) -> Result<String> {
    let mut out = String::with_capacity(path.len());
    let mut rest = path.trim();
    while let Some(pos) = rest.find(['<', '%']) {
        out.push_str(&rest[..pos]);
        let open = rest.as_bytes()[pos];
        let close = if open == b'<' { '>' } else { '%' };
        let tail = &rest[pos + 1..];
        let Some(end) = tail.find(close) else {
            // `%` is legal in folder names; a lone `<` is not.
            if open == b'<' {
                return Err(Error::other(text!("error.path_bracket", path = path)));
            }
            out.push_str(&rest[pos..]);
            return Ok(out);
        };
        let name = &tail[..end];
        if open == b'<' {
            out.push_str(&path_variable(name, now)?);
            rest = &tail[end + 1..];
        } else if let Some(v) = std::env::var_os(name).filter(|_| !name.is_empty()) {
            out.push_str(&v.to_string_lossy());
            rest = &tail[end + 1..];
        } else {
            out.push('%');
            rest = tail;
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Whether the path resolves to a different folder over time.
pub fn is_time_dependent(path: &str) -> bool {
    let p = path.to_lowercase();
    ["<date>", "<time>", "<datetime>", "<day>", "<month>", "<year>"].iter().any(|v| p.contains(v))
}

fn path_variable(name: &str, now: DateTime<Local>) -> Result<String> {
    let key = name.trim().to_lowercase();
    let fmt = |f: &str| Ok(now.format(f).to_string());
    match key.as_str() {
        "date" => return fmt("%Y-%m-%d"),
        "time" => return fmt("%H-%M"),
        "datetime" => return fmt("%Y-%m-%d %H-%M"),
        "day" => return fmt("%d"),
        "month" => return fmt("%m"),
        "year" => return fmt("%Y"),
        _ => {}
    }
    let env = |v: &str| std::env::var(v).ok();
    let home = if cfg!(windows) { env("USERPROFILE") } else { env("HOME") };
    let public = env("PUBLIC");
    let folder = match key.as_str() {
        "my documents" => home.map(|h| (h, "Documents")),
        "my music" => home.map(|h| (h, "Music")),
        "my video" => home.map(|h| (h, "Videos")),
        "my pictures" => home.map(|h| (h, "Pictures")),
        "desktop" => home.map(|h| (h, "Desktop")),
        "all documents" => public.map(|h| (h, "Documents")),
        "all music" => public.map(|h| (h, "Music")),
        "all video" => public.map(|h| (h, "Videos")),
        "all pictures" => public.map(|h| (h, "Pictures")),
        _ => return Err(Error::other(text!("error.path_variable", name = name))),
    };
    folder
        .map(|(base, leaf)| format!("{base}{}{leaf}", std::path::MAIN_SEPARATOR))
        .ok_or_else(|| Error::other(text!("error.path_variable_empty", name = name)))
}

/// Replace `%name%` variables in a command line. Unknown names are left as they are, so
/// ordinary environment variables still reach the command interpreter.
/// Returns the command and whether `%wait%` was present.
pub fn expand_command(command: &str, vars: &HashMap<&str, String>) -> (String, bool) {
    let mut out = String::new();
    let mut wait = false;
    let mut rest = command;
    while let Some(pos) = rest.find('%') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos + 1..];
        match tail.find('%') {
            Some(end) if tail[..end].eq_ignore_ascii_case("wait") => {
                wait = true;
                rest = &tail[end + 1..];
            }
            Some(end) if vars.contains_key(tail[..end].to_lowercase().as_str()) => {
                out.push_str(&shell_safe(&vars[tail[..end].to_lowercase().as_str()]));
                rest = &tail[end + 1..];
            }
            _ => {
                out.push('%');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    (out.trim().to_string(), wait)
}

/// File names end up in `%errs%`. Neutralize characters with a meaning to the command
/// interpreter so that a crafted file name cannot run commands.
fn shell_safe(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            '"' => '\'',
            '&' | '|' | '<' | '>' | '^' | '%' | '!' | '`' | '$' | ';' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// The example from the Allway Sync manual, "How to do one-way synchronization".
    #[test]
    fn manual_date_examples() {
        let t = Local.with_ymd_and_hms(2011, 12, 27, 11, 41, 0).unwrap();
        for (var, want) in [
            ("<date>", "2011-12-27"),
            ("<time>", "11-41"),
            ("<datetime>", "2011-12-27 11-41"),
            ("<day>", "27"),
            ("<month>", "12"),
            ("<Year>", "2011"),
        ] {
            assert_eq!(expand_path(&format!(r"D:\B\{var}"), t).unwrap(), format!(r"D:\B\{want}"));
        }
    }

    #[test]
    fn unknown_variables() {
        let t = Local::now();
        assert!(expand_path(r"D:\<dat>", t).is_err());
        assert!(expand_path(r"D:\<date", t).is_err());
        assert_eq!(expand_path(r"D:\100%", t).unwrap(), r"D:\100%");
        assert_eq!(expand_path(r"D:\%NO_SUCH_VAR_1%\x", t).unwrap(), r"D:\%NO_SUCH_VAR_1%\x");
    }

    #[test]
    fn environment() {
        std::env::set_var("ONESYNC_TEST_DIR", "C:\\here");
        assert_eq!(expand_path(r"%ONESYNC_TEST_DIR%\x", Local::now()).unwrap(), r"C:\here\x");
    }

    #[test]
    fn commands() {
        let vars = HashMap::from([("js", "My Job".to_string()), ("errs", "a&del \"x\".txt".to_string())]);
        let (cmd, wait) = expand_command("%wait% send -s:%JS% -b:%errs% %PATH%", &vars);
        assert!(wait);
        assert_eq!(cmd, "send -s:My Job -b:a_del 'x'.txt %PATH%");
    }
}
