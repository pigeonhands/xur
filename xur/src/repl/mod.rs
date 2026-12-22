//! `xur repl`: an interactive read-eval-print loop.
//!
//! Each entered line is wrapped into module items and ingested into a growing
//! program (see [`session`]); bindings persist across lines by being promoted
//! into the prelude scope. Line editing, history and multi-line continuation
//! are provided by `rustyline`.

mod helper;
mod session;

use std::path::PathBuf;

use anyhow::Result;
use rustyline::Editor;
use rustyline::error::ReadlineError;
use rustyline::history::FileHistory;

use helper::ReplHelper;
use session::Session;

type ReplEditor = Editor<ReplHelper, FileHistory>;

/// Runs the REPL until end-of-input (Ctrl-D) or `:quit`, on a thread with
/// the interpreter's stack: a line recurses as deeply as a program run
/// from a file.
pub fn run() -> Result<()> {
    crate::stack::on_interpreter_stack(read_eval_print)?
}

fn read_eval_print() -> Result<()> {
    let mut session = Session::new()?;
    let mut editor = ReplEditor::new()?;
    editor.set_helper(Some(ReplHelper::default()));
    refresh_completions(&mut editor, &session);
    let history = history_path();
    if let Some(path) = &history {
        let _ = editor.load_history(path);
    }

    println!("xur REPL — :help for commands, Tab to complete, Ctrl-D to exit");
    loop {
        match read_input(&mut editor) {
            Ok(Some(input)) => {
                let _ = editor.add_history_entry(input.as_str());
                match input.trim().strip_prefix(':') {
                    Some(cmd) => {
                        if let Flow::Quit = command(cmd, &mut session) {
                            break;
                        }
                    }
                    None => session.eval(&input),
                }
                refresh_completions(&mut editor, &session);
            }
            Ok(None) => {}                               // blank line
            Err(ReadlineError::Interrupted) => continue, // Ctrl-C abandons the line
            Err(ReadlineError::Eof) => break,            // Ctrl-D exits
            Err(error) => {
                eprintln!("error: {error}");
                break;
            }
        }
    }

    if let Some(path) = &history {
        let _ = editor.save_history(path);
    }
    Ok(())
}

/// Refreshes the completer's candidate names from the current session scope.
fn refresh_completions(editor: &mut ReplEditor, session: &Session) {
    if let Some(helper) = editor.helper_mut() {
        helper.set_names(session.completions());
    }
}

enum Flow {
    Continue,
    Quit,
}

fn command(cmd: &str, session: &mut Session) -> Flow {
    match cmd.trim() {
        "q" | "quit" | "exit" => return Flow::Quit,
        "h" | "help" | "?" => print_help(),
        "reset" => match session.reset() {
            Ok(()) => println!("(session reset)"),
            Err(error) => eprintln!("error: {error}"),
        },
        "" => {}
        other => eprintln!("unknown command `:{other}` — try :help"),
    }
    Flow::Continue
}

/// Reads one complete input, continuing across lines while delimiters are
/// unbalanced so a block/paren/bracket can span lines. `Ok(None)` for a blank
/// first line.
fn read_input(editor: &mut ReplEditor) -> rustyline::Result<Option<String>> {
    let first = editor.readline("xur> ")?;
    if first.trim().is_empty() {
        return Ok(None);
    }
    let mut buffer = first;
    while is_incomplete(&buffer) {
        let more = editor.readline("...  ")?;
        buffer.push('\n');
        buffer.push_str(&more);
    }
    Ok(Some(buffer))
}

fn print_help() {
    println!("commands:");
    println!("  :help, :h      show this help");
    println!("  :reset         forget all definitions, start fresh");
    println!("  :quit, :q      exit (or Ctrl-D)");
    println!();
    println!("Enter an expression to evaluate it, a `let` to bind a value that");
    println!("persists, or a definition (fn/struct/enum/const/use/impl). A trailing");
    println!("`;` evaluates for effect and prints nothing.");
}

/// Whether `src` has unclosed `{`/`(`/`[` (so the REPL should keep reading),
/// skipping delimiters inside string/char literals and `//` or `/* */`
/// comments.
fn is_incomplete(src: &str) -> bool {
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth -= 1,
            quote @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 1, // skip the escaped byte
                        b if b == quote => break,
                        _ => {}
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    depth > 0
}

/// `.xur_history` in the user's home directory, wherever the platform
/// keeps that.
fn history_path() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join(".xur_history"))
}
