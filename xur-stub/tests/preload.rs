//! The stub's constructor, in a host the library is preloaded into.
#![cfg(all(target_os = "linux", feature = "init"))]

mod stub_library;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use stub_library::stub_library;

#[test]
fn the_constructor_starts_the_stub_in_a_host_it_is_preloaded_into() {
    let library = stub_library();
    let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let missing_scripts = folder.path().join("no-scripts");
    let output = Command::new("true")
        .env("LD_PRELOAD", &library)
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &missing_scripts)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[xur-stub] init"), "{stderr}");
    // It looked for the scripts it was pointed at.
    assert!(stderr.contains("not found"), "{stderr}");
}

/// Whether the stub starts in a program of the file name `program`, with
/// `XUR_SKIP_LOAD` as given.
fn starts_in(program: &str, skipped_programs: Option<&str>) -> bool {
    let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let executable = folder.path().join(program);
    // Copied by another process: one that another test starts meanwhile would
    // inherit this one's open file, and a file open for writing can't be run.
    // The shell, since it runs under any name: `sleep` may be one binary with
    // the other coreutils, which goes by its file name to tell which to be.
    let copied = Command::new("cp").arg("/bin/sh").arg(&executable).status();
    assert!(copied.unwrap().success());
    let mut command = Command::new(&executable);
    command
        .args(["-c", "exit 0"])
        .env("LD_PRELOAD", stub_library())
        .env(
            xur_stub::SCRIPT_PATH_VARIABLE,
            folder.path().join("no-scripts"),
        )
        .env_remove(xur_stub::SKIPPED_PROGRAMS_VARIABLE);
    if let Some(list) = skipped_programs {
        command.env(xur_stub::SKIPPED_PROGRAMS_VARIABLE, list);
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{program}: {stderr}");
    stderr.contains("[xur-stub] init")
}

#[test]
fn the_stub_does_nothing_in_a_listed_program() {
    assert!(!starts_in("crashpad_handler", None));
    assert!(starts_in("game", None));
    // A list takes the default one's place, and may be empty.
    assert!(!starts_in("launcher", Some("other, Launcher")));
    assert!(starts_in("crashpad_handler", Some("launcher")));
    assert!(starts_in("crashpad_handler", Some("")));
}

/// The stub is loaded into the wrapper, the game and the game's child alike:
/// `sh` runs `game`, a copy of it, which runs `true`.
#[test]
fn a_config_has_the_script_run_in_the_listed_program_only() {
    let folder = std::env::temp_dir().join(format!("xur-config-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let game = folder.join("game");
    let copied = Command::new("cp").arg("/bin/sh").arg(&game).status();
    assert!(copied.unwrap().success());
    std::fs::write(
        folder.join("mod.xur"),
        "fn stub_main() { std::io::eprintln(\"the mod runs\"); }",
    )
    .unwrap();
    let config = folder.join("config.toml");
    let run = |entry: &str| {
        std::fs::write(&config, format!("[game.Game]\nscript = 'mod.xur'\n{entry}")).unwrap();
        let output = Command::new("sh")
            .arg("-c")
            // More than one command, so that neither shell becomes its last.
            .arg(format!("{} -c 'true; sleep 2; true'; true", game.display()))
            .env("LD_PRELOAD", stub_library())
            .env("XUR_STUB_CONFIG", &config)
            .env_remove(xur_stub::SCRIPT_PATH_VARIABLE)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let on = run("");
    assert_eq!(on.matches("the mod runs").count(), 1, "{on}");
    assert!(on.contains(": no entry in"), "{on}");
    let off = run("enabled = false");
    assert!(!off.contains("the mod runs"), "{off}");
    assert!(off.contains("game: turned off in"), "{off}");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The log file is shared by every stub on the machine, so what is looked for
/// in it is the name of this test's script.
#[test]
fn a_config_can_keep_the_stub_from_writing_its_log_file() {
    let folder = std::env::temp_dir().join(format!("xur-no-log-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("quiet.xur"), "fn stub_main() {}").unwrap();
    let config = folder.join("config.toml");
    std::fs::write(
        &config,
        "[game.sleep]\nscript = 'quiet.xur'\n[stub]\nlog = false",
    )
    .unwrap();
    let output = Command::new("sleep")
        .arg("1")
        .env("LD_PRELOAD", stub_library())
        .env("XUR_STUB_CONFIG", &config)
        .env_remove(xur_stub::SCRIPT_PATH_VARIABLE)
        .env_remove(xur_stub::LOG_VARIABLE)
        .output()
        .unwrap();
    let script = folder.join("quiet.xur").display().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&format!("starting {script}")), "{stderr}");
    let log = std::fs::read_to_string(xur_stub::LOG_FILE_PATH).unwrap_or_default();
    assert!(!log.contains(&script), "{log}");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A script's thread that nothing joins, in a script that never returns.
#[test]
fn the_error_of_a_thread_nothing_joins_is_logged() {
    let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let script = folder.path().join("script.xur");
    std::fs::write(
        &script,
        "use std::thread;\n\
         fn stub_main() {\n    \
             thread::spawn(|| [1][5]);\n    \
             loop { thread::sleep(10); }\n\
         }\n",
    )
    .unwrap();
    let mut host = Command::new("sleep")
        .arg("30")
        .env("LD_PRELOAD", stub_library())
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &script)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = Vec::new();
    for line in BufReader::new(host.stderr.take().unwrap()).lines() {
        said.push(line.unwrap());
        if said.last().is_some_and(|line| line.contains("error:")) {
            break;
        }
    }
    host.kill().unwrap();
    host.wait().unwrap();
    let last = said.last().map_or("", String::as_str);
    assert!(
        last.starts_with("[xur-stub] error: thread error: "),
        "{said:#?}"
    );
    assert!(
        last.ends_with(&format!("(at {}:3:22)", script.display())),
        "{said:#?}"
    );
}
