//! Which package an assembly comes from and which entry of it to take, as
//! re's resolver decides (apps/re/src/lib/nuget.ts in xur.sh): the .NET
//! Framework 4.8 reference pack, netstandard, the .NET reference and runtime
//! packs, else the package of the same name.

use facet::Facet;

use super::feed::ZipEntry;

/// What an entry of a package is.
#[derive(Facet, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Kind {
    /// A reference assembly (`ref/`, `build/…`): declarations only, every
    /// method body `throw null`.
    #[default]
    Reference,
    /// An implementation (`lib/`, `runtimes/<rid>/lib/`).
    Implementation,
    /// Anything else (`tools/`, `analyzers/`, `content/`).
    Other,
}

/// What an entry is, its target framework and runtime id, from its name.
pub fn classify(name: &str) -> (Kind, Option<String>, Option<String>) {
    let parts: Vec<&str> = name.split('/').collect();
    let lower = name.to_lowercase();
    let dir = |i: usize| {
        parts
            .get(i)
            .filter(|_| parts.len() > i + 1)
            .map(|s| s.to_string())
    };
    if lower.starts_with("lib/") {
        (Kind::Implementation, dir(1), None)
    } else if lower.starts_with("runtimes/")
        && parts.get(2).is_some_and(|p| p.eq_ignore_ascii_case("lib"))
    {
        (Kind::Implementation, dir(3), dir(1))
    } else if lower.starts_with("ref/") {
        (Kind::Reference, dir(1), None)
    } else if lower.starts_with("build/") {
        // build/.NETFramework/v4.8/… or build/netstandard2.0/ref/…
        let tfm = match parts.get(1) {
            Some(p) if p.eq_ignore_ascii_case(".NETFramework") => parts
                .get(2)
                .filter(|_| parts.len() > 3)
                .map(|v| format!("net{}", v.trim_start_matches('v').replace('.', ""))),
            _ => dir(1),
        };
        (Kind::Reference, tfm, None)
    } else {
        (Kind::Other, None, None)
    }
}

/// How new a target framework is: `net8.0` > `net6.0` > `netcoreapp3.1` >
/// `netstandard2.1` > `net48` > `net45`; 0 for one it doesn't know.
pub fn tfm_rank(tfm: &str) -> u32 {
    let tfm = tfm.to_lowercase();
    let version = |s: &str| {
        // Two digits each for major and minor, so a version no framework
        // has stays inside its family's range.
        let mut it = s.split('.').map(|n| n.parse::<u32>().unwrap_or(0).min(99));
        it.next().unwrap_or(0) * 100 + it.next().unwrap_or(0)
    };
    if let Some(rest) = tfm.strip_prefix("netcoreapp") {
        return 30_000 + version(rest);
    }
    if let Some(rest) = tfm.strip_prefix("netstandard") {
        return 20_000 + version(rest);
    }
    if let Some(rest) = tfm.strip_prefix("net") {
        if rest.contains('.') {
            return 40_000 + version(rest.split('-').next().unwrap_or(rest));
        }
        // net48, net472: .NET Framework.
        let digits: Vec<u32> = rest.chars().filter_map(|c| c.to_digit(10)).collect();
        if !digits.is_empty() {
            return 10_000
                + digits
                    .iter()
                    .take(3)
                    .enumerate()
                    .map(|(i, d)| d * [100, 10, 1][i])
                    .sum::<u32>();
        }
    }
    0
}

/// Where to look for an assembly: a package and the folders in it, in order.
#[derive(Facet, Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub package: String,
    /// Folders inside the package, searched in order; `{major}` stands for
    /// the package version's major when the assembly's version doesn't say.
    pub folders: Vec<String>,
    /// The package's major version to take, if the assembly's version says.
    pub major: Option<u32>,
}

/// The options that shape a lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub kind: Kind,
    pub tfm: Option<String>,
    pub rid: String,
    pub prerelease: bool,
    pub package: Option<String>,
    pub package_version: Option<String>,
    pub feed: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            kind: Kind::Reference,
            tfm: None,
            rid: super::feed::DEFAULT_RID.into(),
            prerelease: false,
            package: None,
            package_version: None,
            feed: super::feed::NUGET_ORG.into(),
        }
    }
}

fn candidate(package: &str, folders: &[&str], major: Option<u32>) -> Candidate {
    Candidate {
        package: package.into(),
        folders: folders.iter().map(|f| f.to_string()).collect(),
        major,
    }
}

/// Where assembly `name` (`version`, as a reference names it, or empty) is
/// looked for, in order.
pub fn candidates(name: &str, version: &str, options: &Options) -> Vec<Candidate> {
    let implementation = options.kind == Kind::Implementation;
    let own_folders: &[&str] = if implementation {
        &["lib/", "ref/"]
    } else {
        &["ref/", "lib/"]
    };
    if let Some(package) = &options.package {
        return vec![candidate(
            package,
            &["lib/", "ref/", "runtimes/", "build/"],
            None,
        )];
    }
    let lower = name.to_lowercase();
    let major: Option<u32> = version.split('.').next().and_then(|m| m.parse().ok());
    let runtime_pack = format!("Microsoft.NETCore.App.Runtime.{}", options.rid);
    if lower == "mscorlib"
        || (lower.starts_with("system") && major == Some(4) && version.starts_with("4.0.0"))
    {
        // .NET Framework: its implementation ships with Windows, not on NuGet.
        return vec![candidate(
            "Microsoft.NETFramework.ReferenceAssemblies.net48",
            &[
                "build/.NETFramework/v4.8/",
                "build/.NETFramework/v4.8/Facades/",
            ],
            None,
        )];
    }
    if lower == "netstandard" {
        if implementation {
            // Forwarders to the newest .NET's own assemblies.
            let folder = format!("runtimes/{}/lib/", options.rid);
            return vec![candidate(&runtime_pack, &[&folder], None)];
        }
        return if version.starts_with("2.1") {
            vec![candidate(
                "NETStandard.Library.Ref",
                &["ref/netstandard2.1/"],
                None,
            )]
        } else {
            vec![candidate(
                "NETStandard.Library",
                &["build/netstandard2.0/ref/"],
                None,
            )]
        };
    }
    if (lower.starts_with("system.") || lower.starts_with("microsoft.") || lower == "system")
        && major.is_none_or(|m| m >= 5)
    {
        // .NET 5+: the shared framework's reference pack for that major, else
        // its runtime pack (which also has what the reference pack leaves
        // out, like System.Private.CoreLib).
        // The major in the folder when the version says it, else filled in
        // from the package version picked.
        let m = major.map_or("{major}".to_string(), |m| m.to_string());
        let reference_folder = format!("ref/net{m}.0/");
        let reference = candidate("Microsoft.NETCore.App.Ref", &[&reference_folder], major);
        let runtime_folder = format!("runtimes/{}/lib/net{m}.0/", options.rid);
        let runtime = candidate(&runtime_pack, &[&runtime_folder], major);
        let own = candidate(name, own_folders, None);
        return if implementation {
            vec![runtime, own, reference]
        } else {
            vec![reference, own, runtime]
        };
    }
    vec![candidate(name, own_folders, None)]
}

/// The entry for assembly file `file` (`System.Runtime.dll`) in `entries`:
/// in the first of `folders` that has one, the newest target framework's
/// (or `tfm`'s, if given).
pub fn find<'a>(
    entries: &'a [ZipEntry],
    file: &str,
    folders: &[String],
    tfm: Option<&str>,
) -> Option<&'a ZipEntry> {
    let want = format!("/{}", file.to_lowercase());
    folders.iter().find_map(|folder| {
        let folder = folder.to_lowercase();
        entries
            .iter()
            .filter(|e| {
                let name = e.name.to_lowercase();
                name.starts_with(&folder) && name.ends_with(&want)
            })
            .filter(|e| {
                tfm.is_none_or(|t| {
                    classify(&e.name)
                        .1
                        .is_some_and(|x| x.eq_ignore_ascii_case(t))
                })
            })
            .max_by_key(|e| {
                (
                    classify(&e.name).1.map(|t| tfm_rank(&t)).unwrap_or(0),
                    e.name.len(),
                )
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_framework_with_a_huge_version_still_ranks() {
        assert!(tfm_rank("net50000000.0") > tfm_rank("net8.0"));
        assert!(tfm_rank("netcoreapp4294967295.4294967295") > tfm_rank("netcoreapp3.1"));
        assert_eq!(tfm_rank("netstandard2.1"), 20_201);
    }

    fn entry(name: &str) -> ZipEntry {
        ZipEntry {
            name: name.into(),
            method: 0,
            compressed: 0,
            size: 0,
            offset: 0,
        }
    }

    #[test]
    fn entries_are_classified() {
        assert_eq!(
            classify("lib/net8.0/A.dll"),
            (Kind::Implementation, Some("net8.0".into()), None)
        );
        assert_eq!(
            classify("runtimes/win-x64/lib/net9.0/A.dll"),
            (
                Kind::Implementation,
                Some("net9.0".into()),
                Some("win-x64".into())
            )
        );
        assert_eq!(
            classify("ref/net9.0/A.dll"),
            (Kind::Reference, Some("net9.0".into()), None)
        );
        assert_eq!(
            classify("build/.NETFramework/v4.8/mscorlib.dll"),
            (Kind::Reference, Some("net48".into()), None)
        );
        assert_eq!(classify("tools/a.dll").0, Kind::Other);
    }

    #[test]
    fn newest_framework_first() {
        assert!(tfm_rank("net8.0") > tfm_rank("net6.0"));
        assert!(tfm_rank("net6.0") > tfm_rank("netcoreapp3.1"));
        assert!(tfm_rank("netcoreapp3.1") > tfm_rank("netstandard2.1"));
        assert!(tfm_rank("netstandard2.0") > tfm_rank("net48"));
        assert!(tfm_rank("net48") > tfm_rank("net45"));
        assert!(tfm_rank("net8.0-windows") > tfm_rank("net6.0"));
    }

    // The same cases as apps/re/src/lib/nuget.test.ts in xur.sh: keep in step.
    #[test]
    fn candidates_match_the_resolver() {
        let reference = Options::default();
        let implementation = Options {
            kind: Kind::Implementation,
            ..Options::default()
        };
        let ids = |c: Vec<Candidate>| c.into_iter().map(|c| c.package).collect::<Vec<_>>();
        assert_eq!(
            ids(candidates("System.Runtime", "9.0.0.0", &reference)),
            [
                "Microsoft.NETCore.App.Ref",
                "System.Runtime",
                "Microsoft.NETCore.App.Runtime.win-x64"
            ]
        );
        assert_eq!(
            ids(candidates("System.Runtime", "9.0.0.0", &implementation)),
            [
                "Microsoft.NETCore.App.Runtime.win-x64",
                "System.Runtime",
                "Microsoft.NETCore.App.Ref"
            ]
        );
        assert_eq!(
            ids(candidates("mscorlib", "4.0.0.0", &reference)),
            ["Microsoft.NETFramework.ReferenceAssemblies.net48"]
        );
        assert_eq!(
            ids(candidates("System.Xml", "4.0.0.0", &reference)),
            ["Microsoft.NETFramework.ReferenceAssemblies.net48"]
        );
        assert_eq!(
            ids(candidates("netstandard", "2.1.0.0", &reference)),
            ["NETStandard.Library.Ref"]
        );
        assert_eq!(
            ids(candidates("netstandard", "2.0.0.0", &reference)),
            ["NETStandard.Library"]
        );
        assert_eq!(
            ids(candidates("netstandard", "2.0.0.0", &implementation)),
            ["Microsoft.NETCore.App.Runtime.win-x64"]
        );
        assert_eq!(
            ids(candidates("Newtonsoft.Json", "13.0.0.0", &reference)),
            ["Newtonsoft.Json"]
        );
        // No version (load_dependencies names only): the newest .NET.
        assert_eq!(
            candidates("System.Runtime", "9.0.0.0", &reference)[0].folders,
            ["ref/net9.0/"]
        );
        let c = candidates("System.Runtime", "", &reference);
        assert_eq!(c[0].major, None);
        assert_eq!(c[0].folders, ["ref/net{major}.0/"]);
        assert_eq!(c[0].package, "Microsoft.NETCore.App.Ref");
    }

    #[test]
    fn the_newest_framework_entry() {
        let entries = [
            entry("lib/net45/Newtonsoft.Json.dll"),
            entry("lib/net6.0/Newtonsoft.Json.dll"),
            entry("lib/netstandard2.0/Newtonsoft.Json.dll"),
            entry("lib/net6.0/Newtonsoft.Json.xml"),
        ];
        let folders = vec!["ref/".to_string(), "lib/".to_string()];
        let found = find(&entries, "Newtonsoft.Json.dll", &folders, None).unwrap();
        assert_eq!(found.name, "lib/net6.0/Newtonsoft.Json.dll");
        let pinned = find(&entries, "Newtonsoft.Json.dll", &folders, Some("net45")).unwrap();
        assert_eq!(pinned.name, "lib/net45/Newtonsoft.Json.dll");
        assert!(find(&entries, "Other.dll", &folders, None).is_none());
    }
}
