//! `xur stub` — inject the xur-stub into a running process (Linux x86-64).
//!
//! `inject` is the attach-time equivalent of running the stub under
//! `LD_PRELOAD` with `XUR_STUB_PATH`: it `dlopen`s `libxur_stub.so` into a live
//! process (via procodile's ptrace injection) and hands the injected stub a
//! `.xur` script to compile and run — the same `ctor()` → `stub_main()` path the
//! stub uses at launch.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use pewter::elf::ElfFile;
use procodile::{Access, Address, LoadMethod, Process, ProcessHandle};

use crate::cli::StubCommand;

/// The soname produced by `xur-stub/build.rs`.
const STUB_SONAME: &str = "libxur_stub.so";
/// The entry the injected stub exports (see `xur-stub/src/lib.rs`).
const STUB_ENTRY: &str = "xur_stub_run";

pub fn run(command: StubCommand) -> Result<()> {
    match command {
        StubCommand::Path => {
            println!("{}", resolve_stub()?.display());
            Ok(())
        }
        StubCommand::Inject {
            script,
            pid,
            name,
            stub,
            manual,
        } => inject(&script, pid, name.as_deref(), stub, manual),
        StubCommand::GenerateProxy {
            real,
            out,
            forward_to,
            stub,
            no_reexport,
        } => generate_proxy(
            &real,
            &out,
            forward_to.as_deref(),
            stub.as_deref(),
            no_reexport,
        ),
    }
}

/// Locate `libxur_stub.so`: next to the `xur` executable (covers a dev build,
/// where the stub sits beside `xur` in `target/<profile>/`), then common system
/// library directories, then `LD_LIBRARY_PATH`.
fn resolve_stub() -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(STUB_SONAME));
    }
    for base in ["/usr/lib", "/usr/local/lib", "/usr/lib/xur"] {
        candidates.push(Path::new(base).join(STUB_SONAME));
    }
    if let Some(paths) = std::env::var_os("LD_LIBRARY_PATH") {
        for dir in std::env::split_paths(&paths) {
            candidates.push(dir.join(STUB_SONAME));
        }
    }

    if let Some(found) = candidates.iter().find(|p| p.is_file()) {
        return Ok(found.clone());
    }
    bail!(
        "could not find {STUB_SONAME}; build it with `cargo build -p xur-stub` \
         or pass --stub <path>\nlooked in:\n{}",
        candidates
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

/// Injection relies on ptrace; on a permission error add the usual remedies so
/// the user isn't left guessing at a bare "Permission denied".
fn with_ptrace_hint(e: anyhow::Error) -> anyhow::Error {
    let msg = format!("{e:#}");
    if msg.contains("Permission denied") || msg.contains("os error 13") {
        e.context(
            "ptrace is required to inject into a running process; set \
             /proc/sys/kernel/yama/ptrace_scope to 0, run with sudo, or grant the \
             xur binary CAP_SYS_PTRACE",
        )
    } else {
        e
    }
}

/// Open the target process named by `--pid` or `--name`.
fn open_target(pid: Option<u32>, name: Option<&str>) -> Result<ProcessHandle> {
    match (pid, name) {
        (Some(pid), _) => {
            ProcessHandle::open(pid, Access::All).with_context(|| format!("opening pid {pid}"))
        }
        (None, Some(name)) => {
            let matches: Vec<Process> = Process::by_name(name)
                .with_context(|| format!("searching for process {name:?}"))?
                .collect();
            match matches.as_slice() {
                [] => bail!("no running process named {name:?}"),
                [p] => p
                    .open(Access::All)
                    .with_context(|| format!("opening {name:?} (pid {})", p.pid())),
                many => bail!(
                    "{} processes named {name:?}: pids {}; select one with --pid",
                    many.len(),
                    many.iter()
                        .map(|p| p.pid().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }
        (None, None) => bail!("specify a target with --pid <PID> or --name <NAME>"),
    }
}

/// Resolve the runtime address of `xur_stub_run` in the target: the loaded
/// module base plus the symbol's offset within the `.so`.
fn resolve_entry(stub: &Path, base: Address) -> Result<Address> {
    let bytes = std::fs::read(stub).with_context(|| format!("reading {}", stub.display()))?;
    let elf = ElfFile::parse(&bytes).map_err(|e| anyhow!("parsing {}: {e}", stub.display()))?;
    let sym = elf
        .find_symbol(STUB_ENTRY)
        .map_err(|e| anyhow!("reading symbols from {}: {e}", stub.display()))?
        .ok_or_else(|| anyhow!("{} does not export {STUB_ENTRY}", stub.display()))?;
    Ok(Address::from(base.get() + sym.value as usize))
}

fn inject(
    script: &Path,
    pid: Option<u32>,
    name: Option<&str>,
    stub: Option<PathBuf>,
    manual: bool,
) -> Result<()> {
    // Absolute path: the stub runs inside the target, whose CWD may differ.
    let script = script
        .canonicalize()
        .with_context(|| format!("script {}", script.display()))?;
    let script_str = script
        .to_str()
        .ok_or_else(|| anyhow!("script path is not valid UTF-8: {}", script.display()))?;

    let stub = match stub {
        Some(p) => p,
        None => resolve_stub()?,
    };
    if !stub.is_file() {
        bail!("stub not found: {}", stub.display());
    }

    let handle = open_target(pid, name).map_err(with_ptrace_hint)?;

    // 1. Load the stub into the target: the OS loader (dlopen) by default, or a
    //    manual ELF map via --manual. Either way its #[ctor] init() fires but
    //    auto-runs nothing (no XUR_STUB_PATH here), so it returns promptly, and
    //    we get back the loaded base address. dlopen is the default because it
    //    resolves IFUNC/versioned symbols and sets up TLS via the target's linker;
    //    the manual map doesn't do general-dynamic TLS (so it can't load a Rust
    //    cdylib like the stub), and dlopen now works in sandboxes too (the loader
    //    reads the sandbox libc via /proc/<pid>/root and stages the .so into the
    //    target's /tmp).
    let method = if manual {
        LoadMethod::ManualMap
    } else {
        LoadMethod::Loader
    };
    let module = handle
        .load_library(&stub, method)
        .with_context(|| format!("loading {} into the target", stub.display()))
        .map_err(with_ptrace_hint)?;

    // 2. Resolve the injected entry point in the loaded module.
    let entry = resolve_entry(&stub, module.base)?;

    // 3. Write the NUL-terminated script path into the target.
    let mut path_bytes = script_str.as_bytes().to_vec();
    path_bytes.push(0);
    let arg = handle
        .inject_bytes(&path_bytes)
        .context("writing the script path into the target")?;

    // 4. Run xur_stub_run(path) on a detached thread in the target.
    handle
        .execute_remote_detached(entry, arg.get() as u64)
        .context("starting xur_stub_run in the target")?;

    println!("injected {} — running {}", stub.display(), script.display());
    println!("logs: /tmp/xur-stub.log");
    Ok(())
}

/// Generate a proxy library (`--out`) that a game loads in place of `real`,
/// forwarding its exports to `forward_to` and importing `stub` so the OS loader
/// auto-loads the stub (whose ctor runs the script). The output format matches
/// the input (PE or ELF).
fn generate_proxy(
    real: &Path,
    out: &Path,
    forward_to: Option<&str>,
    stub: Option<&str>,
    no_reexport: bool,
) -> Result<()> {
    let data = std::fs::read(real).with_context(|| format!("reading {}", real.display()))?;

    // The forwarders point at a renamed copy of the real library; default to the
    // real library's base name (up to the first dot) so the user renames it to
    // `<base>_orig` — but they can override to anything.
    let real_base = real
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('.').next())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("{} has no usable file name", real.display()))?;
    let forward_to = forward_to.unwrap_or(real_base);
    let out_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("proxy.dll");

    let (bytes, forwarded) = build_proxy(&data, out_name, forward_to, stub, no_reexport)
        .with_context(|| format!("generating a proxy for {}", real.display()))?;
    std::fs::write(out, &bytes).with_context(|| format!("writing {}", out.display()))?;

    println!(
        "wrote {} — forwarded {forwarded} exports to {forward_to}, imports {}",
        out.display(),
        stub.unwrap_or("xur_stub.dll"),
    );
    Ok(())
}

/// Build proxy bytes from the real library's bytes; the format (PE/ELF) is
/// detected from `data`. Returns the proxy and the count of forwarded exports.
/// Kept file-free so it can be unit-tested in memory. The generation itself
/// lives in pewter (`AnyImage::forwarding_proxy`); this picks the default stub
/// name for the format and counts the exports for the status line.
fn build_proxy(
    data: &[u8],
    out_name: &str,
    forward_to: &str,
    stub: Option<&str>,
    no_reexport: bool,
) -> Result<(Vec<u8>, usize)> {
    use pewter::image::{AnyImage, LoadedImage, ProxyConfig};

    let image = AnyImage::load(data).map_err(|e| anyhow!("parsing the real library: {e}"))?;
    let forwarded = image.exports().map(|e| e.len()).unwrap_or(0);
    let payload = match stub {
        Some(name) => name.to_string(),
        None => match image {
            AnyImage::Pe(_) => "xur_stub.dll".to_string(),
            AnyImage::Elf(_) => "libxur_stub.so".to_string(),
        },
    };
    let bytes = image
        .forwarding_proxy(&ProxyConfig {
            module_name: out_name,
            forward_to,
            payload: &payload,
            payload_symbol: STUB_ENTRY,
            reexport: !no_reexport,
        })
        .map_err(|e| anyhow!("{e}"))?;
    Ok((bytes, forwarded))
}

#[cfg(test)]
mod tests {
    use super::build_proxy;
    use pewter::PEFile;
    use pewter::image::{AnyImage, LoadedImage};
    use pewter::pe::{
        coff::ImageFileMachine,
        definition::PEImageDef,
        sections::{SectionFlags, edata::ExportDef},
    };

    /// Build a real DLL exporting `Foo`/`Bar` in memory, generate a proxy for it,
    /// and confirm the proxy re-exports both (forwarded) and imports the stub.
    #[test]
    fn pe_proxy_forwards_exports_and_imports_stub() {
        let mut real = PEImageDef::new_dll(ImageFileMachine::Amd64);
        let code = real
            .new_section(
                ".text",
                SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ,
            )
            .add_data(&[0xC3, 0xC3]) as u32;
        real.add_export_table(
            "real.dll",
            1,
            &[ExportDef::rva("Foo", code), ExportDef::rva("Bar", code + 1)],
        )
        .unwrap();
        let real_bytes = real.write_file().unwrap();

        let (proxy, forwarded) = build_proxy(
            &real_bytes,
            "proxy.dll",
            "real_orig",
            Some("stub.dll"),
            false,
        )
        .unwrap();
        assert_eq!(forwarded, 2);

        let pe = PEFile::parse(&proxy).unwrap();
        let imports = pe.read_import_table().unwrap().expect("import table");
        assert!(
            imports.entries.0.iter().any(|e| e.dll_name == "stub.dll"),
            "proxy must import the stub"
        );

        let names: Vec<String> = AnyImage::load(&proxy)
            .unwrap()
            .exports()
            .unwrap()
            .into_iter()
            .filter_map(|e| e.name)
            .collect();
        assert!(names.contains(&"Foo".to_string()) && names.contains(&"Bar".to_string()));
    }
}
