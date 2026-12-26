//! The lock file of the per-app notes (`app-notes.json.lock`): one writer at a
//! time while notes change, and nothing left behind in the data folder once
//! they are done. Every folder here is a temporary one.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use skynet_brain::app_notes::{AppNotes, FILE_NAME};

fn temp() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("skynet-noteslock-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn lock_file(dir: &Path) -> PathBuf {
    dir.join(format!("{FILE_NAME}.lock"))
}

/// Every name in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn changing_notes_leaves_no_lock_file_behind() {
    let dir = temp();
    let store = AppNotes::in_data_dir(&dir);
    store.add("Mail", "Sign emails with Best, Sam").unwrap();
    assert_eq!(names(&dir), [FILE_NAME], "after add");
    store.add("Mail", "Keep replies short").unwrap();
    store.add("Notes", "Use the Work folder").unwrap();
    assert_eq!(names(&dir), [FILE_NAME], "after more adds");
    assert_eq!(store.remove("Mail").unwrap().as_deref(), Some("Mail"));
    assert_eq!(names(&dir), [FILE_NAME], "after remove");
    // Nothing to remove, a note it has, a note too long: each fails or finds nothing, and tidies up.
    assert_eq!(store.remove("Nobody").unwrap(), None);
    assert!(store.add("Notes", "Use the Work folder").is_err());
    assert!(store.add("Notes", &"x".repeat(500)).is_err());
    assert_eq!(names(&dir), [FILE_NAME], "after the refusals");
    store.remove("Notes").unwrap();
    assert!(names(&dir).is_empty(), "removing the last notes removes the file: {:?}", names(&dir));
    store.add("Mail", "Sign emails with Best, Sam").unwrap();
    store.clear().unwrap();
    assert!(names(&dir).is_empty(), "after clear: {:?}", names(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_note_is_replaced_or_taken_out_in_its_place() {
    let dir = temp();
    let store = AppNotes::in_data_dir(&dir);
    for n in ["a", "b", "c"] {
        store.add("Mail", n).unwrap();
    }
    let lines = |v: &[&str]| ("Mail".to_string(), v.iter().map(|l| l.to_string()).collect::<Vec<_>>());
    assert_eq!(store.replace("mail.exe", "b", Some(" B ")).unwrap(), lines(&["a", "B", "c"]));
    assert_eq!(store.replace("Mail", "B", Some("B")).unwrap(), lines(&["a", "B", "c"]));
    // Refused, and nothing changes: gone, there twice, too long, an app without notes.
    assert!(store.replace("Mail", "b", Some("x")).unwrap_err().contains("any more"));
    assert!(store.replace("Mail", "a", Some("c")).unwrap_err().contains("already"));
    assert!(store.replace("Mail", "a", Some(&"x".repeat(500))).is_err());
    assert!(store.replace("Notes", "a", None).unwrap_err().contains("no notes"));
    assert_eq!(store.all().unwrap(), [lines(&["a", "B", "c"])]);
    assert_eq!(store.replace("Mail", "a", None).unwrap(), lines(&["B", "c"]));
    store.replace("Mail", "B", None).unwrap();
    assert_eq!(store.replace("Mail", "c", None).unwrap(), lines(&[]));
    assert!(names(&dir).is_empty(), "the last note takes the file with it");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_notes_file_that_cannot_be_read_still_leaves_no_lock_file() {
    let dir = temp();
    std::fs::write(dir.join(FILE_NAME), "{ not json").unwrap();
    let store = AppNotes::in_data_dir(&dir);
    assert!(store.add("Mail", "Sign emails with Best, Sam").is_err());
    assert!(store.remove("Mail").is_err());
    assert_eq!(names(&dir), [FILE_NAME]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lock_file_an_older_version_left_is_used_and_then_removed() {
    let dir = temp();
    std::fs::write(lock_file(&dir), "").unwrap();
    let store = AppNotes::in_data_dir(&dir);
    store.add("Mail", "Sign emails with Best, Sam").unwrap();
    assert_eq!(names(&dir), [FILE_NAME]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Open the lock file as another program would and take the lock.
fn hold(dir: &Path) -> std::fs::File {
    let f = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(lock_file(dir)).unwrap();
    #[allow(clippy::incompatible_msrv)]
    f.try_lock().expect("the lock was free");
    f
}

#[test]
fn a_writer_waits_for_whoever_holds_the_lock_and_tidies_up_after_itself() {
    let dir = temp();
    let holder = hold(&dir);
    let (tx, rx) = channel();
    let writer = {
        let dir = dir.clone();
        std::thread::spawn(move || {
            let r = AppNotes::in_data_dir(&dir).add("Mail", "Sign emails with Best, Sam");
            tx.send(r.is_ok()).unwrap();
        })
    };
    // The holder has not let go: nothing is written, and the lock file is not taken from under it.
    assert!(rx.recv_timeout(Duration::from_millis(400)).is_err(), "the writer did not wait");
    assert!(!dir.join(FILE_NAME).exists(), "it wrote while the lock was held");
    assert!(lock_file(&dir).exists());
    drop(holder);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
    writer.join().unwrap();
    assert_eq!(AppNotes::in_data_dir(&dir).all().unwrap(), [("Mail".to_string(), vec!["Sign emails with Best, Sam".to_string()])]);
    assert_eq!(names(&dir), [FILE_NAME]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Run `f(i)` for 0..n on that many threads that start together, the i-th
/// `i * spread_us` microseconds late: writers that arrive while others are
/// done, waiting or in the middle of it.
fn together(n: usize, spread_us: u64, f: impl Fn(usize) -> Result<(), String> + Send + Sync + 'static) {
    let (f, gate) = (Arc::new(f), Arc::new(Barrier::new(n)));
    let threads: Vec<_> = (0..n)
        .map(|i| {
            let (f, gate) = (f.clone(), gate.clone());
            std::thread::spawn(move || {
                gate.wait();
                std::thread::sleep(Duration::from_micros(i as u64 * spread_us));
                f(i)
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap().unwrap();
    }
}

#[test]
fn writers_at_once_lose_no_note_and_leave_no_lock_file() {
    for round in 0..48 {
        let spread = [0, 200, 500, 1000, 2000, 3000][round % 6];
        let dir = temp();
        let d = dir.clone();
        together(8, spread, move |i| {
            AppNotes::in_data_dir(&d).add(&format!("App{i}"), &format!("note {i}")).map(|_| ())
        });
        let all = AppNotes::in_data_dir(&dir).all().unwrap();
        assert_eq!(all.len(), 8, "round {round}: an add was lost: {all:?}");
        assert_eq!(names(&dir), [FILE_NAME], "round {round}");
        // Half of them forgotten at once, the others given one more note meanwhile.
        let d = dir.clone();
        together(8, spread, move |i| {
            let store = AppNotes::in_data_dir(&d);
            if i % 2 == 0 {
                store.remove(&format!("App{i}")).map(|_| ())
            } else {
                store.add(&format!("App{i}"), "one more").map(|_| ())
            }
        });
        let all = AppNotes::in_data_dir(&dir).all().unwrap();
        assert_eq!(all.len(), 4, "round {round}: {all:?}");
        for i in (1..8).step_by(2) {
            let mine = all.iter().find(|(a, _)| *a == format!("App{i}"));
            assert_eq!(mine.map(|(_, notes)| notes.len()), Some(2), "round {round}: App{i} in {all:?}");
        }
        assert_eq!(names(&dir), [FILE_NAME], "round {round}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn programs_at_once_lose_no_note_and_leave_no_lock_file() {
    let home = temp();
    let data = home.join(".skynet");
    let run = |app: String| {
        Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
            .args(["notes", "add", &app, "keep it short"])
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("APPDATA", home.join("AppData").join("Roaming"))
            .env("LOCALAPPDATA", home.join("AppData").join("Local"))
            .env_remove("SKYNET_DATA_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children: Vec<_> = (0..6).map(|i| run(format!("App{i}"))).collect();
    for c in children {
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
    let all = AppNotes::in_data_dir(&data).all().unwrap();
    assert_eq!(all.len(), 6, "an add was lost: {all:?}");
    assert_eq!(names(&data), [FILE_NAME]);
    let _ = std::fs::remove_dir_all(&home);
}
