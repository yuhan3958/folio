use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Instant,
};

use eframe::egui::{ColorImage, Context};
use typst::{
    Library, LibraryExt, World, WorldExt,
    diag::{FileResult, SourceDiagnostic},
    foundations::{Bytes, Datetime, Duration},
    text::{Font, FontBook},
};
use typst_kit::{
    datetime::Time,
    downloader::{Downloader, SystemDownloader},
    files::{FileLoader, FileStore, FsRoot, SystemFiles},
    fonts::{self, FontStore},
    packages::{FsPackages, SystemPackages},
};
use typst_layout::PagedDocument;
use typst_syntax::package::PackageSpec;
use typst_syntax::{FileId, RootedPath, Side, Source, VirtualPath, VirtualRoot};
use typst_utils::{LazyHash, Scalar};

static LIBRARY: LazyLock<LazyHash<Library>> =
    LazyLock::new(|| LazyHash::new(Library::builder().build()));
static FONTS: LazyLock<FontStore> = LazyLock::new(|| {
    let mut store = FontStore::new();
    store.extend(fonts::system());
    store.extend(fonts::embedded());
    store
});

pub struct Snapshot {
    pub revision: u64,
    pub root: PathBuf,
    pub main: PathBuf,
    pub overlay: HashMap<PathBuf, String>,
}

struct Overlay {
    disk: SystemFiles,
    memory: HashMap<FileId, Bytes>,
}

impl FileLoader for Overlay {
    fn load(&self, id: FileId) -> FileResult<Bytes> {
        self.memory
            .get(&id)
            .cloned()
            .map_or_else(|| self.disk.load(id), Ok)
    }
}

struct ProjectWorld {
    main: FileId,
    root: PathBuf,
    files: FileStore<Overlay>,
    time: Time,
    packages: Vec<Package>,
}

fn file_id(root: &Path, path: &Path) -> Option<FileId> {
    Some(
        RootedPath::new(
            VirtualRoot::Project,
            VirtualPath::virtualize(root, path).ok()?,
        )
        .intern(),
    )
}

impl ProjectWorld {
    fn new(snapshot: Snapshot) -> Result<Self, String> {
        let main =
            file_id(&snapshot.root, &snapshot.main).ok_or("Main file is outside the project")?;
        let memory = snapshot
            .overlay
            .into_iter()
            .filter_map(|(path, text)| {
                Some((
                    file_id(&snapshot.root, &path)?,
                    Bytes::new(text.into_bytes()),
                ))
            })
            .collect();
        let disk = SystemFiles::new(
            FsRoot::new(snapshot.root.clone()),
            SystemPackages::new(SystemDownloader::new("Folio")),
        );
        Ok(Self {
            main,
            root: snapshot.root,
            files: FileStore::new(Overlay { disk, memory }),
            time: Time::system(),
            packages: Vec::new(),
        })
    }

    fn path(&self, id: FileId) -> Option<PathBuf> {
        self.files.loader().disk.resolve(id).ok()
    }

    fn diagnostic(&self, diagnostic: &SourceDiagnostic) -> Diagnostic {
        let location = diagnostic
            .span
            .id()
            .zip(self.range(diagnostic.span))
            .and_then(|(id, range)| {
                let source = self.source(id).ok()?;
                let line = source
                    .text()
                    .get(..range.start)?
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count()
                    + 1;
                Some((self.path(id)?, range.start, line))
            });
        let mut message = diagnostic.message.to_string();
        for hint in &diagnostic.hints {
            message.push_str("\n  ");
            message.push_str(&hint.v);
        }
        Diagnostic { message, location }
    }
}

impl World for ProjectWorld {
    fn library(&self) -> &LazyHash<Library> {
        &LIBRARY
    }
    fn book(&self) -> &LazyHash<FontBook> {
        FONTS.book()
    }
    fn main(&self) -> FileId {
        self.main
    }
    fn source(&self, id: FileId) -> FileResult<Source> {
        self.files.source(id)
    }
    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.files.file(id)
    }
    fn font(&self, index: usize) -> Option<Font> {
        FONTS.font(index)
    }
    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        self.time.today(offset)
    }
}

impl typst_ide::IdeWorld for ProjectWorld {
    fn upcast(&self) -> &dyn World {
        self
    }

    fn packages(&self) -> &[Package] {
        &self.packages
    }

    fn files(&self) -> Vec<FileId> {
        let mut files: Vec<_> = self.files.loader().memory.keys().copied().collect();
        let mut dirs = vec![self.root.clone()];
        let mut inspected = 0;
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                inspected += 1;
                if inspected > 4096 {
                    return files;
                }
                let name = entry.file_name();
                if name.to_string_lossy().starts_with('.') {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    dirs.push(entry.path());
                }
                if kind.is_file()
                    && let Some(id) = file_id(&self.root, &entry.path())
                {
                    files.push(id);
                }
            }
        }
        files.sort_unstable_by_key(|id| id.get().vpath().get_with_slash());
        files.dedup();
        files
    }
}

type Package = (PackageSpec, Option<ecow::EcoString>);

fn installed_packages() -> Vec<Package> {
    let mut packages = Vec::new();
    for root in [FsPackages::system_data(), FsPackages::system_cache()]
        .into_iter()
        .flatten()
    {
        for namespace in directories(root.path()) {
            for name in directories(&namespace) {
                for version in directories(&name) {
                    let Some(namespace) = namespace.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let Some(name) = name.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let Some(version) = version.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if let Ok(spec) = format!("@{namespace}/{name}:{version}").parse() {
                        packages.push((spec, None));
                    }
                }
            }
        }
    }
    packages
}

fn directories(root: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
}

fn package_index() -> Vec<Package> {
    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
        version: String,
        description: Option<String>,
    }
    let downloader = SystemDownloader::new("Folio");
    let Ok(bytes) = downloader.download(
        &"Folio package index",
        "https://packages.typst.org/preview/index.json",
    ) else {
        return Vec::new();
    };
    let entries: Vec<Entry> = serde_json::from_slice(&bytes).unwrap_or_default();
    entries
        .into_iter()
        .filter_map(|entry| {
            let spec = format!("@preview/{}:{}", entry.name, entry.version)
                .parse()
                .ok()?;
            Some((spec, entry.description.map(Into::into)))
        })
        .collect()
}

fn signature(world: &ProjectWorld, source: &Source, offset: usize) -> Option<String> {
    use typst::foundations::Value;
    use typst_syntax::{LinkedNode, SyntaxKind};
    let mut node = LinkedNode::new(source.root()).leaf_at(offset, Side::Before)?;
    loop {
        if node.kind() == SyntaxKind::FuncCall {
            let callee = node.children().find(|child| !child.kind().is_trivia())?;
            let Value::Func(function) = typst_ide::analyze_expr(world, &callee)
                .into_iter()
                .next()?
                .0
            else {
                return None;
            };
            let params = function
                .params()
                .map(|param| {
                    let name = param.name().unwrap_or("value");
                    let prefix = if param.variadic() { ".." } else { "" };
                    let suffix = if param.named() { ":" } else { "" };
                    format!("{prefix}{name}{suffix}")
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Some(format!(
                "{}({params})",
                function.name().unwrap_or("function")
            ));
        }
        node = node.parent()?.clone();
    }
}

#[derive(Clone)]
pub struct Diagnostic {
    pub message: String,
    pub location: Option<(PathBuf, usize, usize)>,
}

pub struct Compilation {
    pub revision: u64,
    pub document: Option<Arc<PagedDocument>>,
    pub diagnostics: Vec<Diagnostic>,
    pub elapsed_ms: u128,
    pub page_keys: Vec<u128>,
    pub dependencies: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageKey(pub u128, pub u16);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Query {
    Complete,
    Hover,
    Definition,
}

pub enum LanguageResult {
    Complete(usize, Vec<typst_ide::Completion>, Option<String>),
    Hover(String),
    Definition(PathBuf, usize),
    Empty,
}

pub enum Job {
    Compile(Snapshot),
    Export(Arc<PagedDocument>, PathBuf),
    Render(Arc<PagedDocument>, usize, PageKey),
    Language(
        Snapshot,
        Option<Arc<PagedDocument>>,
        PathBuf,
        usize,
        Query,
        u64,
    ),
}

pub enum Event {
    Compiled(Compilation),
    Exported(Result<PathBuf, String>),
    Rendered(PageKey, Result<ColorImage, String>),
    Language(u64, u64, LanguageResult),
    Failed(String),
}

pub fn spawn(
    ctx: Context,
    language_token: Arc<AtomicU64>,
) -> std::io::Result<(mpsc::Sender<Job>, mpsc::Receiver<Event>)> {
    let (send_job, jobs) = mpsc::channel();
    let (send_event, events) = mpsc::channel();
    std::thread::Builder::new()
        .name("folio-typst".into())
        .spawn(move || {
            let publish = |event| {
                let alive = send_event.send(event).is_ok();
                ctx.request_repaint();
                alive
            };
            while let Ok(job) = jobs.recv() {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                    Job::Compile(snapshot) => {
                        let compiled = compile(snapshot);
                        publish(Event::Compiled(compiled));
                    }
                    Job::Export(doc, path) => {
                        publish(Event::Exported(export_pdf(&doc, path)));
                    }
                    Job::Render(doc, index, key) => {
                        publish(Event::Rendered(key, render_page(&doc, index, key.1)));
                    }
                    Job::Language(snapshot, doc, path, offset, query, token) => {
                        if language_token.load(Ordering::Relaxed) != token {
                            return;
                        }
                        let revision = snapshot.revision;
                        let result = ProjectWorld::new(snapshot)
                            .ok()
                            .and_then(|mut world| {
                                if query == Query::Complete
                                    && let Some(id) = file_id(&world.root, &path)
                                    && let Ok(source) = world.source(id)
                                    && source
                                        .text()
                                        .get(..offset)
                                        .and_then(|text| text.rsplit('"').next())
                                        .is_some_and(|text| text.starts_with('@'))
                                {
                                    static INDEX: LazyLock<Vec<Package>> =
                                        LazyLock::new(package_index);
                                    world.packages = installed_packages();
                                    world.packages.extend(INDEX.iter().cloned());
                                    world
                                        .packages
                                        .sort_by_cached_key(|(spec, _)| spec.to_string());
                                    world.packages.dedup_by(|a, b| a.0 == b.0);
                                }
                                language(&world, doc.as_deref(), &path, offset, query)
                            })
                            .unwrap_or(LanguageResult::Empty);
                        publish(Event::Language(revision, token, result));
                    }
                }));
                if result.is_err()
                    && !publish(Event::Failed(
                        "Typst worker encountered an internal error".into(),
                    ))
                {
                    break;
                }
            }
        })?;
    Ok((send_job, events))
}

fn compile(snapshot: Snapshot) -> Compilation {
    let start = Instant::now();
    let revision = snapshot.revision;
    let mut result = Compilation {
        revision,
        document: None,
        diagnostics: Vec::new(),
        elapsed_ms: 0,
        page_keys: Vec::new(),
        dependencies: Vec::new(),
    };
    match ProjectWorld::new(snapshot) {
        Ok(mut world) => {
            let compiled = typst::compile::<PagedDocument>(&world);
            result
                .diagnostics
                .extend(compiled.warnings.iter().map(|d| world.diagnostic(d)));
            match compiled.output {
                Ok(doc) => {
                    result.page_keys = doc.pages().iter().map(typst_utils::hash128).collect();
                    result.document = Some(Arc::new(doc));
                }
                Err(errors) => result
                    .diagnostics
                    .extend(errors.iter().map(|d| world.diagnostic(d))),
            }
            let (loader, ids) = world.files.dependencies();
            result.dependencies = ids.filter_map(|id| loader.disk.resolve(id).ok()).collect();
        }
        Err(message) => result.diagnostics.push(Diagnostic {
            message,
            location: None,
        }),
    }
    result.elapsed_ms = start.elapsed().as_millis();
    result
}

fn export_pdf(doc: &PagedDocument, path: PathBuf) -> Result<PathBuf, String> {
    let bytes = typst_pdf::pdf(doc, &Default::default()).map_err(|e| {
        e.iter()
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    crate::document::write_atomic(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

fn render_page(doc: &PagedDocument, index: usize, scale: u16) -> Result<ColorImage, String> {
    let page = doc.pages().get(index).ok_or("Page no longer available")?;
    let size = page.frame.size();
    let scale = f64::from(scale) / 16.;
    let width = size.x.to_pt() * scale;
    let height = size.y.to_pt() * scale;
    if !width.is_finite()
        || !height.is_finite()
        || width * height > 16_000_000.
        || width > 8192.
        || height > 8192.
    {
        return Err("Page exceeds the preview raster size limit".into());
    }
    let pixmap = typst_render::render(
        page,
        &typst_render::RenderOptions {
            pixel_per_pt: Scalar::new(scale),
            render_bleed: false,
        },
    );
    Ok(ColorImage::from_rgba_premultiplied(
        [pixmap.width() as usize, pixmap.height() as usize],
        pixmap.data(),
    ))
}

fn language(
    world: &ProjectWorld,
    doc: Option<&PagedDocument>,
    path: &Path,
    offset: usize,
    query: Query,
) -> Option<LanguageResult> {
    let source = world.source(file_id(&world.root, path)?).ok()?;
    if !source.text().is_char_boundary(offset) {
        return None;
    }
    match query {
        Query::Complete => {
            let signature = signature(world, &source, offset);
            let (start, mut items) = typst_ide::autocomplete(world, doc, &source, offset, true)
                .unwrap_or((offset, Vec::new()));
            if let Some(prefix) = source.text().get(start..offset) {
                let prefix = prefix
                    .trim_matches(|c| matches!(c, '"' | '<' | '@'))
                    .to_lowercase();
                if !prefix.is_empty() {
                    items.retain(|item| {
                        item.label.to_lowercase().contains(&prefix)
                            || item
                                .apply
                                .as_ref()
                                .is_some_and(|apply| apply.to_lowercase().contains(&prefix))
                    });
                }
            }
            Some(LanguageResult::Complete(start, items, signature))
        }
        Query::Hover => match typst_ide::tooltip(world, doc, &source, offset, Side::Before)? {
            typst_ide::Tooltip::Text(text) | typst_ide::Tooltip::Code(text) => {
                Some(LanguageResult::Hover(text.to_string()))
            }
        },
        Query::Definition => {
            match typst_ide::definition(world, doc, &source, offset, Side::Before)? {
                typst_ide::Definition::Span(span) => Some(LanguageResult::Definition(
                    world.path(span.id()?)?,
                    world.range(span)?.start,
                )),
                typst_ide::Definition::File(id) => {
                    Some(LanguageResult::Definition(world.path(id)?, 0))
                }
                typst_ide::Definition::Std(_) => language(world, doc, path, offset, Query::Hover),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(text: &str) -> Snapshot {
        let root = std::env::current_dir().unwrap();
        let main = root.join("test-main.typ");
        let overlay = HashMap::from([
            (main.clone(), text.into()),
            (root.join("other.typ"), "Included".into()),
            (root.join("vars.typ"), "#let name = \"Folio\"".into()),
        ]);
        Snapshot {
            revision: 17,
            root,
            main,
            overlay,
        }
    }

    #[test]
    fn overlays_compile_render_and_export() {
        let result = compile(snapshot(
            "#import \"vars.typ\": name\n= #name\n#include \"other.typ\"\n#pagebreak()\nSecond",
        ));
        assert_eq!(result.revision, 17);
        let doc = result.document.expect("overlay compilation");
        assert_eq!(doc.pages().len(), 2);
        let image = render_page(&doc, 0, 12).unwrap();
        assert!(image.resolution()[0] > 100);
        let pdf = typst_pdf::pdf(&doc, &Default::default()).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
    }

    #[test]
    fn reports_compiler_errors() {
        let result = compile(snapshot("#let ="));
        assert!(result.document.is_none());
        assert!(!result.diagnostics.is_empty());
        assert!(result.diagnostics[0].location.is_some());
    }

    #[test]
    fn language_completes_user_binding() {
        let text = "#let folio-test = 42\n#folio";
        let snapshot = snapshot(text);
        let path = snapshot.main.clone();
        let world = ProjectWorld::new(snapshot).unwrap();
        let Some(LanguageResult::Complete(_, items, _)) =
            language(&world, None, &path, text.len(), Query::Complete)
        else {
            panic!("expected completions")
        };
        assert!(items.iter().any(|item| item.label == "folio-test"));
    }
}
