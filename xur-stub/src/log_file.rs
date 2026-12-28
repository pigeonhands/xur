//! The stub's log file, which several processes may load the stub to write to.
//!
//! A game started with the stub preloaded passes it on: the launcher's
//! wrappers have it before the game does, and the programs the game starts
//! after. The log belongs to the process that runs scripts, so a process
//! holds its first lines back until it is known to be that one, and only
//! then empties the file.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

/// A log file, opened for appending when first written to and kept open.
pub(crate) struct LogFile {
    path: &'static str,
    state: Mutex<State>,
}

struct State {
    file: Option<File>,
    /// The lines held back, while they are.
    held: Option<String>,
    /// Whether the file is left alone and lines go nowhere.
    off: bool,
}

impl LogFile {
    pub(crate) const fn new(path: &'static str) -> Self {
        Self {
            path,
            state: Mutex::new(State {
                file: None,
                held: None,
                off: false,
            }),
        }
    }

    /// Leaves the file alone from now on: it is neither made, emptied nor
    /// written to.
    pub(crate) fn turn_off(&self) {
        self.state().off = true;
    }

    /// Whether lines are written to the file.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn is_on(&self) -> bool {
        !self.state().off
    }

    /// Holds back the lines written from now on.
    pub(crate) fn hold(&self) {
        self.state().held.get_or_insert_default();
    }

    /// Empties the file, and then writes the lines held back: this process
    /// runs scripts. Does nothing if none are being held back, so a second
    /// script injected later doesn't empty the log of the first.
    pub(crate) fn start(&self) {
        let mut state = self.state();
        if let Some(held) = state.held.take() {
            if state.off {
                return;
            }
            let _ = std::fs::write(self.path, b"");
            state.append(Path::new(self.path), &held);
        }
    }

    /// Writes `line`, or holds it back.
    pub(crate) fn write_line(&self, line: std::fmt::Arguments<'_>) {
        let mut state = self.state();
        let line = format!("{line}\n");
        match &mut state.held {
            Some(held) => held.push_str(&line),
            None => state.append(Path::new(self.path), &line),
        }
    }

    /// Writes the lines held back without emptying the file.
    pub(crate) fn release(&self) {
        let mut state = self.state();
        if let Some(held) = state.held.take() {
            state.append(Path::new(self.path), &held);
        }
    }

    /// Adds `line` to the file as it is, without the lines held back: this
    /// process runs no script, and the log is another's.
    pub(crate) fn add_line(&self, line: std::fmt::Arguments<'_>) {
        self.state()
            .append(Path::new(self.path), &format!("{line}\n"));
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl State {
    fn append(&mut self, path: &Path, text: &str) {
        if self.off {
            return;
        }
        if self.file.is_none() {
            self.file = OpenOptions::new().create(true).append(true).open(path).ok();
        }
        if let Some(file) = &mut self.file {
            // One write, so that another process's line lands before or
            // after it.
            let _ = file.write_all(text.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two processes' views of one log file, which is removed at the end.
    fn with_logs(name: &str, check: impl FnOnce(&LogFile, &LogFile, &dyn Fn() -> String)) {
        let path = std::env::temp_dir().join(format!("xur-log-{}-{name}", std::process::id()));
        let path: &'static str = path.to_str().unwrap().to_owned().leak();
        std::fs::write(path, "last run\n").unwrap();
        let read = || std::fs::read_to_string(path).unwrap();
        check(&LogFile::new(path), &LogFile::new(path), &read);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_log_is_emptied_when_scripts_start_and_keeps_the_lines_before() {
        with_logs("start", |game, _, read| {
            game.hold();
            game.write_line(format_args!("init"));
            assert_eq!(read(), "last run\n");
            game.start();
            game.write_line(format_args!("compiled"));
            assert_eq!(read(), "init\ncompiled\n");
            // A second start, of a script injected later.
            game.start();
            assert_eq!(read(), "init\ncompiled\n");
        });
    }

    #[test]
    fn a_log_turned_off_leaves_the_file_as_it_is() {
        with_logs("off", |game, _, read| {
            game.turn_off();
            assert!(!game.is_on());
            game.hold();
            game.write_line(format_args!("init"));
            game.start();
            game.write_line(format_args!("compiled"));
            game.add_line(format_args!("no entry"));
            game.release();
            assert_eq!(read(), "last run\n");
        });
    }

    #[test]
    fn a_process_that_runs_no_script_leaves_the_log_alone() {
        with_logs("child", |game, child, read| {
            game.hold();
            game.start();
            game.write_line(format_args!("game"));
            child.hold();
            child.write_line(format_args!("init"));
            assert_eq!(read(), "game\n");
            child.add_line(format_args!("child: no entry"));
            game.write_line(format_args!("game again"));
            assert_eq!(read(), "game\nchild: no entry\ngame again\n");
        });
    }
}
