//! The open files and the programs they are analysed in.
//!
//! A file is analysed as part of a program, and which program decides what
//! its imports mean: `use ::name;` starts at the directory of the script
//! the program is run from. So a file is analysed
//!
//! 1. in the program of an open file that reaches it through its imports
//!    (the entry script being edited along with it), or else
//! 2. as the root of its own program, whose `::` is the nearest directory
//!    above it that holds a `main.xur`, or its own directory if none does.
//!
//! One analysis is kept per root. A change to a file re-analyses the
//! programs it is part of, so the files importing it get new diagnostics;
//! the rest are left as they are.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use tower_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, Url};
use xur_resolve::{LoadOptions, ParseCache, Program};
use xur_runtime::Registry;
use xur_span::{FileLoader, OverlayFileLoader};

use crate::diagnostics::group_diagnostics;
use crate::state::AnalysisState;
use crate::util::uri_to_path;

/// The file that marks the directory a project is run from.
const ENTRY_FILE: &str = "main.xur";

/// An open file as the editor has it.
#[derive(Debug, Clone)]
struct Document {
    uri: Url,
    text: Arc<str>,
}

/// What changed since the programs were last analysed.
#[derive(Debug, Default)]
enum Pending {
    #[default]
    Nothing,
    /// The text of these files.
    Files(BTreeSet<PathBuf>),
    /// Which files are open, so which program each belongs to may differ.
    Everything,
}

impl Pending {
    fn add_file(&mut self, path: PathBuf) {
        match self {
            Pending::Nothing => *self = Pending::Files(BTreeSet::from([path])),
            Pending::Files(files) => {
                files.insert(path);
            }
            Pending::Everything => {}
        }
    }
}

/// The diagnostics of each file that has any.
type Diagnostics = HashMap<Url, Vec<Diagnostic>>;

pub struct Workspace {
    /// The native modules, built once: every analysis reads the same ones.
    registry: Arc<Registry>,
    documents: BTreeMap<PathBuf, Document>,
    /// Counts the changes to `documents`.
    revision: u64,
    pending: Pending,
    /// The analysed programs by root file.
    analyses: BTreeMap<PathBuf, Arc<AnalysisState>>,
    /// The revision of `documents` the analyses were made from.
    analysed_revision: u64,
    /// What the editor was last told is wrong with each file.
    published: Diagnostics,
}

impl Workspace {
    pub fn new() -> Self {
        Self {
            registry: Arc::new(crate::state::registry()),
            documents: BTreeMap::new(),
            revision: 0,
            pending: Pending::Nothing,
            analyses: BTreeMap::new(),
            analysed_revision: 0,
            published: Diagnostics::new(),
        }
    }

    /// Counts the changes made to the open files so far.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The editor opened `uri` with `text`.
    pub fn open(&mut self, uri: Url, text: String) {
        let Some(path) = uri_to_path(&uri) else {
            return;
        };
        let text = text.into();
        self.documents.insert(path, Document { uri, text });
        self.revision += 1;
        self.pending = Pending::Everything;
    }

    /// The text of the open file `uri` is now `text`.
    pub fn change(&mut self, uri: &Url, text: String) {
        let Some(path) = uri_to_path(uri) else {
            return;
        };
        match self.documents.get_mut(&path) {
            Some(document) => {
                document.text = text.into();
                self.pending.add_file(path);
            }
            None => {
                let (uri, text) = (uri.clone(), text.into());
                self.documents.insert(path, Document { uri, text });
                self.pending = Pending::Everything;
            }
        }
        self.revision += 1;
    }

    /// The file `uri` changed on disk.
    pub fn saved(&mut self, uri: &Url) {
        if let Some(path) = uri_to_path(uri) {
            self.pending.add_file(path);
            self.revision += 1;
        }
    }

    /// The editor closed `uri`: it is read from disk from now on.
    pub fn close(&mut self, uri: &Url) {
        let Some(path) = uri_to_path(uri) else {
            return;
        };
        if self.documents.remove(&path).is_some() {
            self.revision += 1;
            self.pending = Pending::Everything;
        }
    }

    /// The analysis to answer questions about the file `uri` from: of the
    /// program it is the root of, else of one that reaches it.
    pub fn analysis_for(&self, uri: &Url) -> Option<Arc<AnalysisState>> {
        let path = uri_to_path(uri)?;
        self.analyses
            .get(&path)
            .or_else(|| self.analyses.values().find(|a| a.contains(&path)))
            .cloned()
    }

    /// The root file of the program the file `uri` is analysed in.
    #[cfg(test)]
    pub fn root_of(&self, uri: &Url) -> Option<PathBuf> {
        let path = uri_to_path(uri)?;
        if self.analyses.contains_key(&path) {
            return Some(path);
        }
        let (root, _) = self.analyses.iter().find(|(_, a)| a.contains(&path))?;
        Some(root.clone())
    }

    /// The work of bringing the analyses up to date with the open files,
    /// if they are not. It can be done on another thread, and its result
    /// handed to [`Workspace::store`].
    pub fn outdated(&mut self) -> Option<Snapshot> {
        if self.analysed_revision == self.revision {
            return None;
        }
        Some(Snapshot {
            revision: self.revision,
            registry: Arc::clone(&self.registry),
            documents: self.documents.clone(),
            pending: std::mem::take(&mut self.pending),
            analyses: self.analyses.clone(),
        })
    }

    /// Takes the analyses of a snapshot, unless newer ones are already
    /// here. Returns the files whose diagnostics changed, with their
    /// diagnostics now: empty for a file with nothing wrong any more.
    pub fn store(&mut self, analysed: Analysed) -> Vec<(Url, Vec<Diagnostic>)> {
        if analysed.revision < self.analysed_revision {
            return Vec::new();
        }
        self.analysed_revision = analysed.revision;
        self.analyses = analysed.analyses;
        let mut changed = Vec::new();
        for (uri, diagnostics) in &analysed.diagnostics {
            if self.published.get(uri) != Some(diagnostics) {
                changed.push((uri.clone(), diagnostics.clone()));
            }
        }
        for uri in self.published.keys() {
            if !analysed.diagnostics.contains_key(uri) {
                changed.push((uri.clone(), Vec::new()));
            }
        }
        changed.sort_by(|a, b| a.0.cmp(&b.0));
        self.published = analysed.diagnostics;
        changed
    }

    /// An analysis of the program the file `uri` is in, with that file
    /// reading `text` instead. It is not kept.
    pub fn analysis_with(&self, uri: &Url, text: String) -> Option<Speculation> {
        let path = uri_to_path(uri)?;
        let root = match self.analyses.get(&path) {
            Some(_) => path.clone(),
            None => {
                let reaching = self.analyses.iter().find(|(_, a)| a.contains(&path));
                reaching.map_or_else(|| path.clone(), |(root, _)| root.clone())
            }
        };
        let mut documents = self.documents.clone();
        let (uri, text) = (uri.clone(), text.into());
        documents.insert(path, Document { uri, text });
        Some(Speculation {
            root,
            registry: Arc::clone(&self.registry),
            documents,
        })
    }
}

/// A program to analyse with one file's text replaced: see
/// [`Workspace::analysis_with`].
pub struct Speculation {
    root: PathBuf,
    registry: Arc<Registry>,
    documents: BTreeMap<PathBuf, Document>,
}

impl Speculation {
    pub fn analyse(&self) -> Option<AnalysisState> {
        load(&self.root, &self.documents, &self.registry).ok()
    }
}

/// The open files at one revision, and the analyses made before it.
pub struct Snapshot {
    revision: u64,
    registry: Arc<Registry>,
    documents: BTreeMap<PathBuf, Document>,
    pending: Pending,
    analyses: BTreeMap<PathBuf, Arc<AnalysisState>>,
}

/// The analyses of a [`Snapshot`].
pub struct Analysed {
    revision: u64,
    analyses: BTreeMap<PathBuf, Arc<AnalysisState>>,
    diagnostics: Diagnostics,
}

impl Snapshot {
    /// Analyses the programs the changes touched and decides which
    /// program each open file belongs to.
    pub fn analyse(self) -> Analysed {
        let Snapshot {
            revision,
            registry,
            documents,
            pending,
            mut analyses,
        } = self;
        let mut diagnostics = Diagnostics::new();
        let mut analyse =
            |root: &Path, analyses: &mut BTreeMap<_, _>| match load(root, &documents, &registry) {
                Ok(analysis) => {
                    analyses.insert(root.to_owned(), Arc::new(analysis));
                }
                Err(error) => {
                    let diagnostic = Diagnostic {
                        message: format!("failed to load: {error}"),
                        severity: Some(DiagnosticSeverity::ERROR),
                        ..Default::default()
                    };
                    let uri = documents[root].uri.clone();
                    diagnostics.entry(uri).or_default().push(diagnostic);
                }
            };

        // The programs a change is part of.
        let outdated: Vec<PathBuf> = match &pending {
            Pending::Nothing => Vec::new(),
            Pending::Files(files) => analyses
                .iter()
                .filter(|(_, analysis)| files.iter().any(|file| analysis.contains(file)))
                .map(|(root, _)| root.clone())
                .collect(),
            Pending::Everything => analyses.keys().cloned().collect(),
        };
        for root in outdated {
            analyses.remove(&root);
            if documents.contains_key(&root) {
                analyse(&root, &mut analyses);
            }
        }
        // An open file no program reaches is the root of its own.
        for path in documents.keys() {
            if !analyses.values().any(|analysis| analysis.contains(path)) {
                analyse(path, &mut analyses);
            }
        }
        // A root another program reaches is analysed there. Of two that
        // reach each other, the first by path is the root.
        let roots: Vec<PathBuf> = analyses.keys().cloned().collect();
        for root in roots {
            let reached = analyses.iter().any(|(other, analysis)| {
                *other != root
                    && analysis.contains(&root)
                    && !(root < *other && analyses[&root].contains(other))
            });
            if reached {
                analyses.remove(&root);
            }
        }

        for analysis in analyses.values() {
            let found = analysis.diagnostics();
            for (uri, file_diagnostics) in group_diagnostics(analysis, &found) {
                let published = diagnostics.entry(uri).or_default();
                // A file in two programs is diagnosed in both.
                for diagnostic in file_diagnostics {
                    if !published.contains(&diagnostic) {
                        published.push(diagnostic);
                    }
                }
            }
        }
        Analysed {
            revision,
            analyses,
            diagnostics,
        }
    }
}

/// Loads, resolves and checks the program rooted at `root`, reading the
/// open files from `documents` and the rest from disk.
fn load(
    root: &Path,
    documents: &BTreeMap<PathBuf, Document>,
    registry: &Arc<Registry>,
) -> std::io::Result<AnalysisState> {
    // The prelude is the same on every reload: parse it once.
    static PARSED_PRELUDE: LazyLock<ParseCache> = LazyLock::new(ParseCache::new);
    let texts = documents
        .iter()
        .map(|(path, document)| (path.clone(), document.text.to_string()))
        .collect();
    let loader = OverlayFileLoader::new(texts);
    let project_root = project_root(&loader, root);
    let options = LoadOptions {
        prelude: Some(xur_std::PRELUDE),
        parse_cache: Some(&PARSED_PRELUDE),
        project_root: project_root.as_deref(),
    };
    let natives = Box::new(Arc::clone(registry));
    let (program, diagnostics) =
        Program::load_with_options(root, Box::new(loader), natives, options)?;
    let uris = documents
        .iter()
        .map(|(path, document)| (path.clone(), document.uri.clone()))
        .collect();
    Ok(AnalysisState::with_diagnostics(
        program,
        Arc::clone(registry),
        diagnostics,
        Arc::new(uris),
    ))
}

/// The directory `::` stands for in a program rooted at `root` that no
/// open entry script reaches: the nearest directory above the file that
/// holds a `main.xur`. `None` if there is none, which leaves it the
/// directory of `root`.
fn project_root(loader: &dyn FileLoader, root: &Path) -> Option<PathBuf> {
    root.ancestors()
        .skip(1)
        .find(|directory| loader.is_file(&directory.join(ENTRY_FILE)))
        .map(Path::to_owned)
}
