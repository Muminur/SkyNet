//! `%LOCALAPPDATA%\SkyNet\Logs\app.log`: one line per event worth seeing
//! after the fact (the popover's shows and hides, what the session did with
//! a request). Kept under 256 KiB: a full file starts over.

use std::io::Write;

/// Nothing is logged from here on: the uninstaller removes the log, and a line
/// would make its folder again (`forget`).
pub fn off() {
    OFF.store(true, std::sync::atomic::Ordering::Relaxed);
}

static OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Append one line, with the time in milliseconds first.
pub fn line(what: &str) {
    if !OFF.load(std::sync::atomic::Ordering::Relaxed) {
        write_line(&log_path(), what);
    }
}

/// The file `line` appends to: `%LOCALAPPDATA%\SkyNet\Logs\app.log`. This
/// crate's own unit tests log to a file in the temporary folder instead (the
/// session tests run `session::run` against fake brains, and what it logs
/// is not what the SkyNet installed on this PC should have in its log).
fn log_path() -> std::path::PathBuf {
    #[cfg(test)]
    {
        std::env::temp_dir().join("skynet-app-unit-tests").join("app.log")
    }
    #[cfg(not(test))]
    {
        crate::paths::logs_dir().join("app.log")
    }
}

/// One writer at a time: the lock covers the size check and the open too, so
/// two threads never both start the file over.
static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn write_line(path: &std::path::Path, what: &str) {
    // The whole line, newline included, in one write: `writeln!` on a file
    // writes it in pieces (the time, the space, the text, the newline), and
    // another thread's pieces land between them.
    let text = format!("{} {what}\n", crate::history::now_ms());
    let _one_at_a_time = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let _ = std::fs::create_dir_all(dir);
    let full = std::fs::metadata(path).is_ok_and(|m| m.len() > 256 * 1024);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(!full).write(true).truncate(full).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("skynet-applog-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// The popover, the session, the voice and the live threads all log: a
    /// line is one write under one lock, so two never run into each other
    /// ("...203 1797662262203asked...").
    #[test]
    fn many_threads_write_only_whole_lines() {
        let dir = scratch("threads");
        let path = dir.join("Logs").join("app.log");
        let (threads, each) = (8, 40);
        let writers: Vec<_> = (0..threads)
            .map(|t| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for n in 0..each {
                        write_line(&path, &format!("thread {t} line {n} {}", "x".repeat(120)));
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let log = std::fs::read_to_string(&path).unwrap();
        assert!(log.ends_with('\n'), "the last line is whole");
        let mut seen = std::collections::BTreeSet::new();
        for l in log.lines() {
            let w: Vec<&str> = l.split(' ').collect();
            assert!(
                w.len() == 6 && w[0].parse::<u64>().is_ok() && w[1] == "thread" && w[3] == "line" && w[5] == "x".repeat(120),
                "not one whole line: {l:?}"
            );
            assert!(seen.insert((w[2].to_string(), w[4].to_string())), "written twice: {l:?}");
        }
        assert_eq!(seen.len(), threads * each, "every line is there");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The session tests drive `session::run` with fake brains, and `run`
    /// logs ("asked: ...", "brain error stopped: Task stopped: the file is
    /// read-only"). Under `cargo test` those lines went to the real
    /// %LOCALAPPDATA%\SkyNet\Logs\app.log, next to the installed app's own,
    /// where a person reading it for what happened would find a test's.
    #[test]
    fn unit_tests_never_log_to_the_real_app_log() {
        let real = crate::paths::logs_dir().join("app.log");
        let used = log_path();
        assert_ne!(used, real, "the tests write the real log");
        assert!(used.starts_with(std::env::temp_dir()), "{used:?} is not under the temporary folder");
    }

    #[test]
    fn a_line_goes_to_the_log_path() {
        let mark = format!("applog test {} {}", std::process::id(), crate::history::now_ms());
        line(&mark);
        let log = std::fs::read_to_string(log_path()).unwrap_or_default();
        assert!(log.lines().any(|l| l.ends_with(&mark)), "not in {:?}", log_path());
    }

    #[test]
    fn a_full_file_starts_over() {
        let dir = scratch("full");
        let path = dir.join("app.log");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "x".repeat(300 * 1024)).unwrap();
        write_line(&path, "fresh");
        let log = std::fs::read_to_string(&path).unwrap();
        assert!(log.ends_with(" fresh\n") && log.lines().count() == 1, "{} bytes", log.len());
        write_line(&path, "next");
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2, "under the limit it appends");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
