//! `xur stub generate-proxy` and `add-needed`: libraries that make the system's
//! loader load the stub with the game.

use std::path::Path;

use anyhow::{Context, Result, anyhow};

use xur_std::stub_install::{
    ELF_LIBRARY_FILE_NAME as STUB_SONAME, PE_LIBRARY_FILE_NAME, RUN_SCRIPT_SYMBOL as STUB_ENTRY,
};

/// Edit a game's own ELF library in place to add a `DT_NEEDED` on the stub, so
/// the OS loader auto-loads it when the game loads that library (like
/// `patchelf --add-needed`). The stub's ctor then runs the script.
pub(super) fn add_needed(real: &Path, out: &Path, stub: Option<&str>) -> Result<()> {
    use pewter::image::AnyImage;

    let soname = stub.unwrap_or(STUB_SONAME);
    let data = std::fs::read(real).with_context(|| format!("reading {}", real.display()))?;
    let mut image =
        AnyImage::load(&data).map_err(|e| anyhow!("parsing {}: {e}", real.display()))?;
    let elf = image.as_elf_mut().ok_or_else(|| {
        anyhow!(
            "{} is not an ELF; `add-needed` is ELF-only (use `generate-proxy` for PE)",
            real.display()
        )
    })?;
    elf.add_needed(soname)
        .map_err(|e| anyhow!("adding DT_NEEDED {soname} to {}: {e}", real.display()))?;
    let bytes = image.write_file().map_err(|e| anyhow!("{e}"))?;
    std::fs::write(out, &bytes).with_context(|| format!("writing {}", out.display()))?;

    println!("wrote {} — added DT_NEEDED {soname}", out.display());
    println!(
        "swap it in for {}; the loader must be able to find {soname} \
         (beside it, in an RPATH/RUNPATH, or on LD_LIBRARY_PATH)",
        real.display(),
    );
    Ok(())
}

/// Generate a proxy library (`--out`) that a game loads in place of `real`,
/// forwarding its exports to `forward_to` and importing `stub` so the OS loader
/// auto-loads the stub (whose ctor runs the script). The output format matches
/// the input (PE or ELF).
pub(super) fn generate_proxy(
    real: &Path,
    out: &Path,
    forward_to: Option<&str>,
    stub: Option<&str>,
) -> Result<()> {
    let data = std::fs::read(real).with_context(|| format!("reading {}", real.display()))?;

    let real_name = real
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("{} has no usable file name", real.display()))?;
    let out_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("proxy.dll");

    let proxy = build_proxy(&data, real_name, out_name, forward_to, stub)
        .with_context(|| format!("generating a proxy for {}", real.display()))?;
    std::fs::write(out, &proxy.bytes).with_context(|| format!("writing {}", out.display()))?;

    println!(
        "wrote {} — {} exports forwarded to {}, loads {}",
        out.display(),
        proxy.forwarded,
        proxy.forward_to,
        proxy.payload,
    );
    println!(
        "place {} next to the game as {} and rename the real library to {}",
        out.display(),
        out_name,
        proxy.forward_to,
    );
    Ok(())
}

/// A generated proxy and the resolved names used, for the status line.
pub(super) struct Proxy {
    pub(super) bytes: Vec<u8>,
    /// Exports in the real library (forwarded for PE; resolved transitively for ELF).
    forwarded: usize,
    /// The renamed real library the proxy defers to.
    forward_to: String,
    /// The payload the proxy makes the loader auto-load.
    payload: String,
}

/// The default name of the renamed real library, inserting `_orig` before the
/// first extension: PE forwarder modules drop the extension (`version` →
/// `version_orig`), while an ELF `DT_NEEDED` keeps the full soname (`libz.so.1`
/// → `libz_orig.so.1`).
pub(super) fn default_renamed(real_name: &str, is_pe: bool) -> String {
    let (stem, ext) = match real_name.find('.') {
        Some(i) => real_name.split_at(i),
        None => (real_name, ""),
    };
    if is_pe {
        format!("{stem}_orig")
    } else {
        format!("{stem}_orig{ext}")
    }
}

/// Build proxy bytes from the real library's bytes; the format (PE/ELF) is
/// detected from `data`. Returns the proxy and the count of forwarded exports.
/// Kept file-free so it can be unit-tested in memory. The generation itself
/// lives in pewter (`AnyImage::forwarding_proxy`); this picks the default stub
/// name for the format and counts the exports for the status line.
pub(super) fn build_proxy(
    data: &[u8],
    real_name: &str,
    out_name: &str,
    forward_to: Option<&str>,
    stub: Option<&str>,
) -> Result<Proxy> {
    use pewter::image::{AnyImage, LoadedImage, ProxyConfig};

    let image = AnyImage::load(data).map_err(|e| anyhow!("parsing the real library: {e}"))?;
    let forwarded = image.exports().map(|e| e.len()).unwrap_or(0);
    let is_pe = matches!(image, AnyImage::Pe(_));

    let forward_to = match forward_to {
        Some(name) => name.to_string(),
        None => default_renamed(real_name, is_pe),
    };
    let payload = match stub {
        Some(name) => name.to_string(),
        None if is_pe => PE_LIBRARY_FILE_NAME.to_string(),
        None => STUB_SONAME.to_string(),
    };

    let bytes = image
        .forwarding_proxy(&ProxyConfig {
            module_name: out_name,
            forward_to: &forward_to,
            payload: &payload,
            payload_symbol: STUB_ENTRY,
        })
        .map_err(|e| anyhow!("{e}"))?;
    Ok(Proxy {
        bytes,
        forwarded,
        forward_to,
        payload,
    })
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

        let proxy = build_proxy(
            &real_bytes,
            "real.dll",
            "proxy.dll",
            Some("real_orig"),
            Some("stub.dll"),
        )
        .unwrap();
        assert_eq!(proxy.forwarded, 2);
        assert_eq!(proxy.forward_to, "real_orig");
        assert_eq!(proxy.payload, "stub.dll");

        let pe = PEFile::parse(&proxy.bytes).unwrap();
        let imports = pe.read_import_table().unwrap().expect("import table");
        assert!(
            imports.entries.0.iter().any(|e| e.dll_name == "stub.dll"),
            "proxy must import the stub"
        );

        let names: Vec<String> = AnyImage::load(&proxy.bytes)
            .unwrap()
            .exports()
            .unwrap()
            .into_iter()
            .filter_map(|e| e.name)
            .collect();
        assert!(names.contains(&"Foo".to_string()) && names.contains(&"Bar".to_string()));
    }

    /// The default renamed-library name inserts `_orig`: PE drops the extension
    /// (forwarder module names have none), ELF keeps the full soname.
    #[test]
    fn default_renamed_is_format_aware() {
        use super::default_renamed;
        assert_eq!(default_renamed("version.dll", true), "version_orig");
        assert_eq!(default_renamed("libz.so.1", false), "libz_orig.so.1");
        assert_eq!(default_renamed("libfoo.so", false), "libfoo_orig.so");
        // No extension: just append.
        assert_eq!(default_renamed("thing", true), "thing_orig");
    }
}
