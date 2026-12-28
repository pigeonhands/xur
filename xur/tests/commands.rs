//! The commands as they are run: what they accept, print and exit with.
#![cfg(feature = "cli")]

mod common;

use clap::Parser;
use common::{TempDir, stderr, stdout, xur};

const TWO_FUNCTIONS: &str = "\
fn other() { std::io::println(\"other\"); }
fn main() { std::io::println(\"main\"); }
";

#[test]
fn run_starts_at_the_entry_function_named() {
    let dir = TempDir::new("run-entry");
    let output = xur(&dir.0, &["run", "--entry", "other", "-"], TWO_FUNCTIONS);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "other\n");

    let output = xur(&dir.0, &["run", "--entry", "missing", "-"], TWO_FUNCTIONS);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no function `missing`"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn run_prints_the_error_of_a_thread_nothing_joins() {
    let dir = TempDir::new("run-thread-error");
    let program = "\
fn main() {
    std::thread::spawn(|| 1 / 0);
    std::thread::sleep(1000);
}
";
    let output = xur(&dir.0, &["run", "-"], program);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        "error in a thread nothing joined: attempt to divide by zero (at <stdin>:2:27)\n"
    );
}

#[test]
fn run_checked_can_be_strict() {
    let dir = TempDir::new("run-strict");
    let program = "fn main() { let mixed = [1, \"a\"]; }\n";
    let output = xur(&dir.0, &["run", "--checked", "-"], program);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let output = xur(&dir.0, &["run", "--checked", "--strict", "-"], program);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("Warning"), "{}", stderr(&output));
}

#[test]
fn check_reads_a_program_from_stdin() {
    let dir = TempDir::new("check-stdin");
    dir.write("helpers.xur", "pub fn double(n: i64) -> i64 { n * 2 }");
    let output = xur(
        &dir.0,
        &["check", "-"],
        "use ::helpers;\nfn main() { helpers::double(1); }\n",
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "no type errors in `<stdin>`\n");

    let output = xur(
        &dir.0,
        &["check", "-"],
        "fn main() { let n: i64 = \"one\"; }\n",
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("<stdin>:1:26"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn debug_commands_read_stdin_and_directories() {
    let dir = TempDir::new("debug-inputs");
    let program = "fn main() { let n = 1; }\n";
    dir.write("project/main.xur", program);
    for stage in ["tokens", "ast", "resolve", "bytecode"] {
        let from_stdin = xur(&dir.0, &["debug", stage, "-"], program);
        assert!(
            from_stdin.status.success(),
            "{stage}: {}",
            stderr(&from_stdin)
        );
        assert!(!stdout(&from_stdin).is_empty(), "{stage}");
        let from_directory = xur(&dir.0, &["debug", stage, "project"], "");
        assert!(
            from_directory.status.success(),
            "{stage}: {}",
            stderr(&from_directory)
        );
        // Positions name the file, so only the listings that have none
        // are the same for both.
        if stage == "bytecode" {
            assert_eq!(stdout(&from_stdin), stdout(&from_directory));
        }
    }
}

#[test]
fn debug_api_lists_the_native_modules() {
    let dir = TempDir::new("debug-api");
    let output = xur(&dir.0, &["debug", "api"], "");
    assert!(output.status.success(), "{}", stderr(&output));
    let listing = stdout(&output);
    assert!(listing.contains("\nmodule std::fs\n"), "{listing}");
    assert!(
        listing.contains("\n    fn read_to_string(path: str) -> Result<str, Error>\n"),
        "{listing}"
    );

    let output = xur(&dir.0, &["debug", "api", "--json"], "");
    assert!(output.status.success(), "{}", stderr(&output));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let modules = json["modules"].as_array().unwrap();
    assert!(modules.iter().any(|module| module["path"] == "std::fs"));
}

#[test]
fn lsp_accepts_the_stdio_flag_editors_pass() {
    let cli = xur::cli::Cli::try_parse_from(["xur", "lsp", "--stdio"]);
    assert!(matches!(
        cli.map(|cli| cli.command),
        Ok(xur::cli::Command::Lsp { .. })
    ));
}

/// The lines the REPL prints for `input`, without its banner.
fn repl(name: &str, input: &str) -> (Vec<String>, String) {
    let dir = TempDir::new(name);
    let output = xur(&dir.0, &["repl"], input);
    let errors = stderr(&output);
    assert!(output.status.success(), "{errors}");
    let lines = stdout(&output).lines().skip(1).map(str::to_owned).collect();
    (lines, errors)
}

#[test]
fn the_repl_evaluates_a_line_that_ends_in_a_comment() {
    let (lines, errors) = repl("repl-comment", "1 + 1 // note\n");
    assert_eq!(lines, ["2"], "{errors}");
}

#[test]
fn the_repl_recurses_as_deeply_as_a_program_run_from_a_file() {
    let (lines, errors) = repl(
        "repl-depth",
        // Each level calls back in through a native method, which takes
        // native stack.
        "fn depth(n: i64) -> i64 { if n == 0 { 0 } else { [n].map(|m| depth(m - 1))[0] + 1 } }\ndepth(4000)\n",
    );
    assert_eq!(lines, ["4000"], "{errors}");
}

#[test]
fn the_repl_shows_what_a_line_printed_before_its_value() {
    let (lines, errors) = repl("repl-flush", "std::io::print(\"a\");\n1 + 1\n");
    assert_eq!(lines, ["a2"], "{errors}");
}

#[test]
fn the_repl_keeps_an_item_written_with_an_attribute() {
    let (lines, errors) = repl(
        "repl-attribute",
        "#[repr(u8)] enum Level { Low = 1, High = 2 }\nLevel::High as u8\n",
    );
    assert_eq!(lines, ["2"], "{errors}");
}

#[cfg(unix)]
#[test]
fn ctrl_c_stops_a_running_program_with_an_error() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let dir = TempDir::new("run-interrupt");
    let program =
        "fn main() { std::io::println(\"started\"); let n = 0; while true { n += 1; } }\n";
    let mut child = common::spawn_xur(&dir.0, &["run", "-"], program);
    // Give the program time to start its loop.
    std::thread::sleep(Duration::from_millis(1500));
    let interrupted = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(interrupted.success());

    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("the program kept running after the interrupt");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    // It ended by reporting the interrupt, not by being killed by it.
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "started\n");
    assert!(
        stderr(&output).contains("interrupted"),
        "{}",
        stderr(&output)
    );
}

/// In a terminal, what a line prints without a newline is on screen before
/// the next prompt. Needs `script` to give the REPL a terminal.
#[cfg(unix)]
#[test]
fn the_repl_flushes_what_a_line_printed_before_prompting_again() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let repl = format!("{} repl", env!("CARGO_BIN_EXE_xur"));
    let terminal = Command::new("script")
        .args(["-qec", &repl, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut terminal) = terminal else {
        eprintln!("skipped: `script` is not installed");
        return;
    };
    let mut input = terminal.stdin.take().unwrap();
    for line in ["std::io::print(\"shown\");\n", ":quit\n"] {
        input.write_all(line.as_bytes()).unwrap();
        input.flush().unwrap();
        std::thread::sleep(Duration::from_millis(700));
    }
    drop(input);
    let output = terminal.wait_with_output().unwrap();
    let screen = stdout(&output);
    // Between the first prompt and the second: the line as typed, then
    // what it printed.
    let after_first_prompt = screen.split("xur> ").nth(1).unwrap_or_default();
    let printed = after_first_prompt.rsplit('\n').next().unwrap_or_default();
    assert!(printed.starts_with("shown"), "{screen:?}");
}

/// Runs `xur stub launch` on a shell that prints the variables a stub reads.
#[cfg(target_os = "linux")]
fn launched(directory: &TempDir, options: &[&str]) -> std::process::Output {
    let mut arguments = vec!["stub", "launch"];
    arguments.extend(options);
    let show = "echo \"$LD_PRELOAD|$XUR_STUB_PATH|$XUR_STUB_CONFIG\"; exit 7";
    arguments.extend(["--", "sh", "-c", show]);
    std::process::Command::new(env!("CARGO_BIN_EXE_xur"))
        .args(arguments)
        .current_dir(&directory.0)
        .env("XDG_CONFIG_HOME", &directory.0)
        .env("LD_PRELOAD", "")
        .env_remove("XUR_STUB_PATH")
        .output()
        .unwrap()
}

#[test]
#[cfg(target_os = "linux")]
fn launch_becomes_the_games_command_with_the_stub_added() {
    let dir = TempDir::new("launch");
    // Not a library: the loader says so and goes on.
    dir.write("stub.so", "");
    dir.write("mod.xur", "fn stub_main() {}");
    dir.write("games.toml", "[stub]\nlinux = 'stub.so'");
    let at = |file: &str| dir.0.canonicalize().unwrap().join(file);

    let output = launched(&dir, &["--stub", "stub.so", "--script", "mod.xur"]);
    let expected = format!("{}|{}|\n", at("stub.so").display(), at("mod.xur").display());
    assert_eq!(stdout(&output), expected, "{}", stderr(&output));
    assert_eq!(output.status.code(), Some(7));

    let output = launched(&dir, &["--stub", "stub.so", "--example", "hello"]);
    let shown = stdout(&output);
    assert!(shown.ends_with("/xur-stub/example/hello.xur|\n"), "{shown}");

    let output = launched(&dir, &["--config", "games.toml"]);
    let shown = stdout(&output);
    assert!(shown.starts_with(&format!("{}||", at("stub.so").display())));
    assert!(shown.ends_with("/games.toml\n"), "{shown}");
}

#[test]
#[cfg(target_os = "linux")]
fn launch_starts_the_game_whatever_is_wrong() {
    let dir = TempDir::new("launch-wrong");
    dir.write("stub.so", "");
    dir.write("broken.toml", "[game.a]\nscrpt = 'x'");
    for (options, said) in [
        (vec!["--stub", "none.so"], "none.so"),
        (vec!["--stub", "stub.so", "--script", "no.xur"], "no.xur"),
        (vec!["--stub", "stub.so", "--example", "nope"], "no example"),
        (vec!["--config", "broken.toml"], "unknown field `scrpt`"),
    ] {
        let output = launched(&dir, &options);
        assert_eq!(stdout(&output), "||\n", "{options:?}");
        assert_eq!(output.status.code(), Some(7));
        assert!(stderr(&output).contains(said), "{}", stderr(&output));
    }
}

/// A command as Steam's for a Windows game, with a shell for Proton.
#[test]
#[cfg(target_os = "linux")]
fn launch_gives_a_windows_game_its_script_and_no_preload() {
    let dir = TempDir::new("launch-windows");
    dir.write("Game.exe", "");
    dir.write("mod.xur", "fn stub_main() {}");
    let launch = |config: &str| {
        dir.write("games.toml", config);
        std::process::Command::new(env!("CARGO_BIN_EXE_xur"))
            .args(["stub", "launch", "--config", "games.toml", "--", "sh", "-c"])
            .arg("echo \"$LD_PRELOAD|$XUR_STUB_PATH|$WINEDLLOVERRIDES|$XUR_STUB_LOG\"")
            .arg(dir.0.join("Game.exe"))
            .current_dir(&dir.0)
            .env("LD_PRELOAD", "")
            .env("WINEDLLOVERRIDES", "dxgi=n")
            .env_remove("XUR_STUB_LOG")
            .env_remove("XUR_STUB_PATH")
            .output()
            .unwrap()
    };
    let script = dir.0.canonicalize().unwrap().join("mod.xur");
    let output = launch("[game.Game]\nscript = 'mod.xur'");
    assert_eq!(
        stdout(&output),
        format!("|Z:{}|dxgi=n|\n", script.display())
    );
    let output = launch("[game.Game]\nscript = 'mod.xur'\n[stub]\nlog = false");
    assert!(stdout(&output).ends_with("|dxgi=n|0\n"));
    for (config, said) in [
        ("[game.Other]\nscript = 'mod.xur'", "no entry"),
        (
            "[game.Game]\nscript = 'mod.xur'\nenabled = false",
            "turned off",
        ),
        // There is no stub to install.
        (
            "[game.Game]\nscript = 'mod.xur'\nproxy_dll = 'winhttp'\n[stub]\nwindows = 'no.dll'",
            "no.dll",
        ),
    ] {
        let output = launch(config);
        assert_eq!(stdout(&output), "||dxgi=n|\n", "{config}");
        assert!(stderr(&output).contains(said), "{}", stderr(&output));
    }
}

#[test]
fn launch_options_are_one_line_for_a_listed_game() {
    let dir = TempDir::new("launch-options");
    dir.write(
        "games.toml",
        "[game.Mine]\nscript = 'gone.xur'\nenabled = false",
    );
    let options = |game: &str| {
        let arguments = ["stub", "launch-options", "--config", "games.toml", game];
        xur(&dir.0, &arguments, "")
    };
    let output = options("mine");
    let line = stdout(&output);
    assert!(line.contains(" stub launch --config "), "{line}");
    assert!(line.ends_with("/games.toml -- %command%\n"), "{line}");
    let notes = stderr(&output);
    assert!(notes.contains("Mine is turned off"), "{notes}");
    assert!(notes.contains("gone.xur is not there"), "{notes}");
    assert!(!options("other").status.success());
}

/// A folder with a native game, `Mega.x86_64`, and room for the user's config.
#[cfg(target_os = "linux")]
fn with_game(name: &str) -> TempDir {
    let dir = TempDir::new(name);
    let mut program = "\x7fELF".to_owned() + &"\0".repeat(60);
    program.replace_range(18..19, ">"); // 62: x86-64
    dir.write("game/Mega.x86_64", &program);
    dir.write("stub.so", "");
    dir
}

#[cfg(target_os = "linux")]
fn add_game(dir: &TempDir, options: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_xur"))
        .args(["stub", "add-game", "game"])
        .args(options)
        .current_dir(&dir.0)
        .env("XDG_CONFIG_HOME", dir.0.join("config"))
        .env("HOME", &dir.0)
        .env_remove("XUR_STUB_LOG")
        .output()
        .unwrap()
}

#[test]
#[cfg(target_os = "linux")]
fn add_game_makes_a_config_and_a_script_that_checks() {
    let dir = with_game("add-game");
    let read = |file: &str| std::fs::read_to_string(dir.0.join(file)).unwrap();
    let output = add_game(&dir, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).ends_with(" stub launch -- %command%\n"));
    assert_eq!(stdout(&output).lines().count(), 1);

    let config = read("config/xur/xur-stub.toml");
    let entry = "\n[game.Mega]\nscript = \"Mega/main.xur\"\n\
                 # false keeps the entry and runs nothing.\nenabled = true\n";
    assert!(config.ends_with(entry), "{config}");
    assert!(config.contains("\nlog = true\n"), "{config}");
    let script = "config/xur/Mega/main.xur";
    let checked = xur(&dir.0, &["check", "--strict", script], "");
    assert!(checked.status.success(), "{}", stderr(&checked));

    // What it wrote is what the other commands read.
    let options = ["stub", "launch-options", "--config"];
    let path = "config/xur/xur-stub.toml";
    let listed = xur(&dir.0, &[&options[..], &[path, "mega"]].concat(), "");
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert_eq!(stderr(&listed), "");

    // Listed now: neither place takes it again, and nothing changes.
    for again in [&[][..], &["--script", script]] {
        let output = add_game(&dir, again);
        assert!(!output.status.success());
        assert!(stderr(&output).contains("lists it already"));
    }
    assert_eq!(read("config/xur/xur-stub.toml"), config);
}

#[test]
#[cfg(target_os = "linux")]
fn add_game_leaves_what_is_there_as_it_is() {
    let dir = with_game("add-game-kept");
    let read = |file: &str| std::fs::read_to_string(dir.0.join(file)).unwrap();
    let mine = "# mine\n[game.Other]\nscript = 'o.xur' # keep\n[stub]\nlinux='stub.so'";
    dir.write("real.toml", mine);
    std::os::unix::fs::symlink("real.toml", dir.0.join("mine.toml")).unwrap();
    dir.write("Mega/main.xur", "// my script");
    let output = add_game(&dir, &["--config", "mine.toml"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!stderr(&output).contains("wrote"), "{}", stderr(&output));
    assert_eq!(read("Mega/main.xur"), "// my script");
    let config = read("real.toml");
    let added = config.strip_prefix(mine).unwrap();
    assert!(added.starts_with("\n\n[game.Mega]\n"), "{added}");
    assert!(dir.0.join("mine.toml").is_symlink());

    dir.write("broken.toml", "[game.a]\nscrpt = 'x'\n");
    let output = add_game(&dir, &["--config", "broken.toml"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("unknown field `scrpt`"));
    assert_eq!(read("broken.toml"), "[game.a]\nscrpt = 'x'\n");
}

#[test]
#[cfg(target_os = "linux")]
fn add_game_can_write_in_the_games_folder() {
    let dir = with_game("add-game-folder");
    dir.write("game/xur-script", "elsewhere.xur");
    let read = |file: &str| std::fs::read_to_string(dir.0.join(file)).unwrap();
    let output = add_game(&dir, &["--in-game-folder"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("in place of"),
        "{}",
        stderr(&output)
    );
    let config = read("game/xur-stub.toml");
    assert!(config.contains("script = \"xur/main.xur\""), "{config}");
    // The user's own `log` stays in charge.
    assert!(!config.contains("log ="), "{config}");
    assert!(dir.0.join("game/xur/main.xur").is_file());
    assert!(!dir.0.join("config").exists());

    // An entry elsewhere would not count.
    let output = add_game(&dir, &[]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("game/xur-stub.toml lists it already"));
    assert!(!dir.0.join("config").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn add_game_takes_the_name_steam_shows() {
    let dir = with_game("add-game-steam");
    let steamapps = ".local/share/Steam/steamapps";
    std::fs::create_dir_all(dir.0.join(steamapps).join("common")).unwrap();
    let installed = dir.0.join(steamapps).join("common/Mega Folder");
    std::fs::rename(dir.0.join("game"), installed).unwrap();
    dir.write(
        &format!("{steamapps}/appmanifest_1.acf"),
        "\"AppState\"\n{\n\t\"name\"\t\t\"Mega: Game™\"\n\t\"installdir\"\t\t\"Mega Folder\"\n}\n",
    );
    let add = |game: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_xur"))
            .args(["stub", "add-game", game])
            .current_dir(&dir.0)
            .env("XDG_CONFIG_HOME", dir.0.join("config"))
            .env("HOME", &dir.0)
            .output()
            .unwrap()
    };
    let unknown = stderr(&add("mega"));
    assert!(unknown.contains("  Mega: Game™"), "{unknown}");
    let missing = stderr(&add("no/such/game"));
    assert!(missing.contains("no/such/game"), "{missing}");
    let output = add("mega game");
    assert!(output.status.success(), "{}", stderr(&output));
    let config = std::fs::read_to_string(dir.0.join("config/xur/xur-stub.toml")).unwrap();
    assert!(config.contains("[game.Mega]"), "{config}");
}
