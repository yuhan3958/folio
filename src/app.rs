use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use crate::recovery::{Recovery, RecoveryWriter};
use eframe::egui::{self, Id, Key, Modifiers, Ui};

use crate::{
    compiler::{self, Compilation, Event, Job, LanguageResult, Query, Snapshot},
    config::Config,
    document::Document,
    editor::Editor,
    preview::Preview,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    New,
    Open,
    OpenProject,
    Save,
    SaveAs,
    Close,
    NextTab,
    Find,
    Replace,
    Go,
    Complete,
    Compile,
    Export,
    Quick,
    Settings,
    Definition,
    Symbols,
    Undo,
    Redo,
}

const KEYS: &[(Modifiers, Key, Action)] = &[
    (Modifiers::CTRL, Key::N, Action::New),
    (Modifiers::CTRL, Key::O, Action::Open),
    (
        Modifiers::CTRL.plus(Modifiers::SHIFT),
        Key::S,
        Action::SaveAs,
    ),
    (Modifiers::CTRL, Key::S, Action::Save),
    (Modifiers::CTRL, Key::W, Action::Close),
    (Modifiers::CTRL, Key::Tab, Action::NextTab),
    (Modifiers::CTRL, Key::F, Action::Find),
    (Modifiers::CTRL, Key::H, Action::Replace),
    (Modifiers::CTRL, Key::G, Action::Go),
    (Modifiers::CTRL, Key::Space, Action::Complete),
    (Modifiers::CTRL, Key::B, Action::Compile),
    (
        Modifiers::CTRL.plus(Modifiers::SHIFT),
        Key::E,
        Action::Export,
    ),
    (Modifiers::CTRL, Key::P, Action::Quick),
    (Modifiers::CTRL, Key::Comma, Action::Settings),
    (Modifiers::NONE, Key::F12, Action::Definition),
];

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Find,
    Replace,
    Go,
    Quick,
    Settings,
    Symbols,
}

enum Confirm {
    Tab(u64),
    Exit,
    Delete(PathBuf),
    Overwrite(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct QueryTarget {
    doc: u64,
    offset: usize,
    query: Query,
}

struct CompletionList {
    start: usize,
    end: usize,
    items: Vec<typst_ide::Completion>,
    selected: usize,
    signature: Option<String>,
}

type Worker = (mpsc::Sender<Job>, mpsc::Receiver<Event>);

pub struct FolioApp {
    config: Config,
    docs: Vec<Document>,
    editors: HashMap<u64, Editor>,
    active: usize,
    next_id: u64,
    main: Option<u64>,
    project: Option<PathBuf>,
    folders: HashMap<PathBuf, Result<Vec<(PathBuf, bool)>, String>>,
    revision: u64,
    deadline: Option<Instant>,
    compiling: Option<u64>,
    worker: Option<Worker>,
    result: Option<Compilation>,
    preview: Preview,
    preview_target: Option<(PathBuf, PathBuf)>,
    export: Option<(u64, PathBuf)>,
    status: String,
    tool: Option<Tool>,
    focus_tool: bool,
    needle: String,
    replacement: String,
    line: usize,
    quick_files: Vec<PathBuf>,
    confirm: Option<Confirm>,
    project_edit: Option<(PathBuf, &'static str, String)>,
    exit: bool,
    show_diagnostics: bool,
    title: String,
    last_watch: Instant,
    stamps: HashMap<PathBuf, Option<SystemTime>>,
    recovery_due: Option<Instant>,
    recovery: RecoveryWriter,
    font_loaded: bool,
    font_ready: Arc<std::sync::atomic::AtomicBool>,
    focus_editor: bool,
    token: u64,
    language_token: Arc<AtomicU64>,
    target: Option<QueryTarget>,
    hover_due: Option<Instant>,
    hover_text: Option<String>,
    completion: Option<CompletionList>,
}

impl FolioApp {
    fn empty(config: Config) -> Self {
        Self {
            config,
            docs: vec![],
            editors: HashMap::new(),
            active: 0,
            next_id: 1,
            main: None,
            project: None,
            folders: HashMap::new(),
            revision: 0,
            deadline: None,
            compiling: None,
            worker: None,
            result: None,
            preview: Preview::default(),
            preview_target: None,
            export: None,
            status: "Ready".into(),
            tool: None,
            focus_tool: false,
            needle: String::new(),
            replacement: String::new(),
            line: 1,
            quick_files: vec![],
            confirm: None,
            project_edit: None,
            exit: false,
            show_diagnostics: false,
            title: String::new(),
            last_watch: Instant::now(),
            stamps: HashMap::new(),
            recovery_due: None,
            recovery: RecoveryWriter::default(),
            font_loaded: false,
            font_ready: Arc::default(),
            focus_editor: true,
            token: 0,
            language_token: Arc::new(AtomicU64::new(0)),
            target: None,
            hover_due: None,
            hover_text: None,
            completion: None,
        }
    }
    pub fn new(config: Config) -> Self {
        let mut app = Self::empty(config);
        if app.config.zoom != 1. {
            app.preview.manual_zoom();
        }
        let recovery = RecoveryWriter::load();
        if let Some(recovery) = recovery
            && !recovery.docs.is_empty()
        {
            app.project = recovery.project.filter(|p| p.is_dir());
            app.docs = recovery.docs;
            app.active = recovery.active.min(app.docs.len() - 1);
            app.main = recovery
                .main
                .filter(|id| app.docs.iter().any(|d| d.id == *id));
            app.next_id = app
                .docs
                .iter()
                .map(|doc| doc.id)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            for doc in &mut app.docs {
                reconcile_disk(doc);
            }
            app.status = "Recovered unsaved documents".into();
        }
        for arg in std::env::args_os().skip(1) {
            app.open(PathBuf::from(arg));
        }
        if app.docs.is_empty() {
            app.add(None, String::new());
        }
        app.invalidate(false);
        app
    }

    fn current(&self) -> &Document {
        &self.docs[self.active]
    }
    fn editor(&mut self) -> &mut Editor {
        self.editors.entry(self.docs[self.active].id).or_default()
    }

    fn invalidate(&mut self, recover: bool) {
        self.revision = self.revision.wrapping_add(1);
        if self.export.take().is_some() {
            self.status = "Document changed before PDF export started".into();
        }
        self.deadline = self
            .config
            .auto_compile
            .then(|| Instant::now() + Duration::from_millis(self.config.debounce_ms));
        self.token = self.token.wrapping_add(1);
        self.language_token.store(self.token, Ordering::Relaxed);
        self.target = None;
        self.hover_due = None;
        self.hover_text = None;
        self.completion = None;
        if recover {
            self.recovery_due = Some(Instant::now() + Duration::from_millis(700));
        }
    }

    fn add(&mut self, path: Option<PathBuf>, text: String) {
        self.docs.push(Document::new(self.next_id, path, text));
        self.next_id = self.next_id.saturating_add(1);
        self.active = self.docs.len() - 1;
        self.focus_editor = true;
        self.invalidate(true);
    }

    fn switch(&mut self, index: usize) {
        if index == self.active {
            return;
        }
        self.active = index;
        self.focus_editor = true;
        if self.main.is_none() {
            self.invalidate(false);
        } else {
            self.token = self.token.wrapping_add(1);
            self.language_token.store(self.token, Ordering::Relaxed);
            self.target = None;
            self.completion = None;
            self.hover_text = None;
            self.hover_due = None;
        }
    }

    fn open(&mut self, path: PathBuf) {
        let result = path.canonicalize().and_then(|path| {
            if path.is_dir() {
                return Ok((path, None));
            }
            if self.docs.iter().any(|doc| doc.path.as_ref() == Some(&path)) {
                return Ok((path, None));
            }
            fs::read_to_string(&path).map(|text| (path, Some(text)))
        });
        match result {
            Ok((path, _)) if path.is_dir() => {
                remember(&mut self.config.recent_projects, &path);
                self.project = Some(path);
                self.folders.clear();
                self.main = None;
                self.invalidate(true);
            }
            Ok((path, text)) => {
                remember(&mut self.config.recent_files, &path);
                if let Some(text) = text {
                    self.add(Some(path), text);
                } else if let Some(index) = self
                    .docs
                    .iter()
                    .position(|doc| doc.path.as_ref() == Some(&path))
                {
                    self.switch(index);
                }
            }
            Err(error) => self.status = format!("{}: {error}", path.display()),
        }
    }

    fn save(&mut self, index: usize, as_new: bool) -> bool {
        let doc = &self.docs[index];
        let mut dialog = rfd::FileDialog::new()
            .add_filter("Typst document", &["typ"])
            .set_file_name(doc.title());
        if let Some(parent) = doc
            .path
            .as_deref()
            .and_then(Path::parent)
            .or(self.project.as_deref())
        {
            dialog = dialog.set_directory(parent);
        }
        let new_path = as_new || doc.path.is_none();
        let path = if new_path {
            dialog.save_file()
        } else {
            doc.path.clone()
        };
        let Some(mut path) = path else { return false };
        if path.extension().is_none() && new_path {
            path.set_extension("typ");
        }
        if let Some((parent, name)) = path
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .zip(path.file_name())
        {
            path = parent.join(name);
        }
        if self
            .docs
            .iter()
            .enumerate()
            .any(|(i, doc)| i != index && doc.path.as_ref() == Some(&path))
        {
            self.status = "That file is already open in another tab".into();
            return false;
        }
        if !new_path && stamp(&path) != self.docs[index].stamp {
            reconcile_disk(&mut self.docs[index]);
        }
        if !new_path && self.docs[index].changed_on_disk {
            let answer = rfd::MessageDialog::new()
                .set_title("File changed externally")
                .set_description("Overwrite the current file on disk with this tab?")
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                return false;
            }
        }
        if new_path
            && path.exists()
            && self.docs[index].path.as_ref() != Some(&path)
            && rfd::MessageDialog::new()
                .set_title("Replace file?")
                .set_description(path.display().to_string())
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                != rfd::MessageDialogResult::Yes
        {
            return false;
        }
        match self.docs[index].save(path.clone()) {
            Ok(()) => {
                remember(&mut self.config.recent_files, &path);
                self.status = format!("Saved {}", path.display());
                self.folders.clear();
                self.invalidate(true);
                true
            }
            Err(error) => {
                self.status = format!("{}: {error}", path.display());
                false
            }
        }
    }

    fn close(&mut self, id: u64) {
        let Some(index) = self.docs.iter().position(|doc| doc.id == id) else {
            return;
        };
        self.docs.remove(index);
        self.editors.remove(&id);
        self.main = self.main.filter(|main| *main != id);
        if self.docs.is_empty() {
            self.add(None, String::new());
        } else {
            self.active = self
                .active
                .saturating_sub(usize::from(index < self.active))
                .min(self.docs.len() - 1);
        }
        self.invalidate(true);
    }

    fn root_for(&self, doc: &Document) -> PathBuf {
        if let Some(root) = &self.project
            && doc.path.as_ref().is_none_or(|p| p.starts_with(root))
        {
            return root.clone();
        }
        doc.path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok()?.canonicalize().ok())
            .unwrap_or_else(std::env::temp_dir)
    }

    fn path_for(&self, doc: &Document, root: &Path) -> PathBuf {
        doc.path
            .clone()
            .unwrap_or_else(|| root.join(format!(".folio-untitled-{}.typ", doc.id)))
    }

    fn snapshot(&self, doc: &Document) -> Snapshot {
        let root = self.root_for(doc);
        let main = self.path_for(doc, &root);
        let overlay = self
            .docs
            .iter()
            .filter(|d| d.path.as_ref().is_none_or(|p| p.starts_with(&root)))
            .map(|d| (self.path_for(d, &root), d.text.clone()))
            .collect();
        Snapshot {
            revision: self.revision,
            root,
            main,
            overlay,
        }
    }

    fn send(&mut self, ctx: &egui::Context, job: Job) -> bool {
        if self.worker.is_none() {
            match compiler::spawn(ctx.clone(), self.language_token.clone()) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.status = error.to_string();
                    return false;
                }
            }
        }
        if self
            .worker
            .as_ref()
            .is_some_and(|(send, _)| send.send(job).is_ok())
        {
            return true;
        }
        self.worker = None;
        self.status = "Typst worker disconnected".into();
        false
    }

    fn compile_target(&self) -> &Document {
        self.main
            .and_then(|id| self.docs.iter().find(|doc| doc.id == id))
            .unwrap_or_else(|| self.current())
    }

    fn compile(&mut self, ctx: &egui::Context, force: bool) {
        if self.compiling.is_some() {
            if force {
                self.deadline = Some(Instant::now());
            }
            return;
        }
        self.deadline = None;
        if !force
            && self
                .result
                .as_ref()
                .is_some_and(|r| r.revision == self.revision)
        {
            return;
        }
        let doc = self.compile_target();
        let snapshot = self.snapshot(doc);
        if self.send(ctx, Job::Compile(snapshot)) {
            self.compiling = Some(self.revision);
        }
    }

    fn export(&mut self, ctx: &egui::Context, path: PathBuf) {
        if let Some(result) = &self.result
            && result.revision == self.revision
        {
            if let Some(doc) = result.document.clone() {
                self.send(ctx, Job::Export(doc, path));
            } else {
                self.status = "Fix compilation errors before exporting".into();
            }
        } else {
            self.export = Some((self.revision, path));
            self.compile(ctx, false);
            if self.compiling != Some(self.revision) {
                self.deadline = Some(Instant::now());
            }
        }
    }

    fn events(&mut self, ctx: &egui::Context) {
        while let Some((_, receiver)) = &self.worker {
            let event = match receiver.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.compiling = None;
                    self.preview.pending = None;
                    self.status = "Typst worker disconnected".into();
                    break;
                }
            };
            match event {
                Event::Compiled(result) => {
                    self.compiling = None;
                    if result.revision != self.revision {
                        continue;
                    }
                    if let Some(doc) = &result.document {
                        let target = self.compile_target();
                        let root = self.root_for(target);
                        self.preview_target = Some((root.clone(), self.path_for(target, &root)));
                        self.preview.set(doc.clone(), result.page_keys.clone());
                    } else {
                        self.show_diagnostics = true;
                    }
                    self.stamps = result
                        .dependencies
                        .iter()
                        .map(|path| (path.clone(), stamp(path)))
                        .collect();
                    self.result = Some(result);
                    if let Some((revision, path)) = self.export.take()
                        && revision == self.revision
                    {
                        self.export(ctx, path);
                    }
                }
                Event::Exported(result) => {
                    self.status = match result {
                        Ok(path) => format!("Exported {}", path.display()),
                        Err(error) => error,
                    }
                }
                Event::Rendered(key, image) => {
                    if let Err(error) = self.preview.texture(ctx, key, image) {
                        self.status = error;
                    }
                }
                Event::Language(revision, token, answer)
                    if revision == self.revision && token == self.token =>
                {
                    match answer {
                        LanguageResult::Complete(start, items, signature) => {
                            let end = self.target.map_or(start, |target| target.offset);
                            if end == self.editor().cursor
                                && (!items.is_empty() || signature.is_some())
                            {
                                self.completion = Some(CompletionList {
                                    start,
                                    end,
                                    items,
                                    selected: 0,
                                    signature,
                                });
                            }
                        }
                        LanguageResult::Hover(text) => self.hover_text = Some(text),
                        LanguageResult::Definition(path, offset) => self.navigate(path, offset),
                        LanguageResult::Empty => {
                            if self.target.is_some_and(|q| q.query == Query::Definition) {
                                self.status = "Definition unavailable".into();
                            }
                        }
                    }
                }
                Event::Language(..) => {}
                Event::Failed(message) => {
                    self.status = message;
                    self.compiling = None;
                    self.preview.pending = None;
                }
            }
        }
    }

    fn navigate(&mut self, path: PathBuf, offset: usize) {
        let existing = self
            .docs
            .iter()
            .position(|doc| self.path_for(doc, &self.root_for(doc)) == path);
        if let Some(index) = existing {
            self.switch(index);
        } else {
            self.open(path.clone());
            if self
                .current()
                .path
                .as_ref()
                .is_none_or(|p| path.canonicalize().ok().as_ref() != Some(p))
            {
                return;
            }
        }
        let text = &self.current().text;
        let mut offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        self.editor().selection = Some(offset..offset);
    }

    fn request_language(&mut self, ctx: &egui::Context, query: Query, offset: usize) {
        if !self.config.language {
            return;
        }
        let current = self.current();
        let target = QueryTarget {
            doc: current.id,
            offset,
            query,
        };
        let snapshot = self.snapshot(current);
        let path = snapshot.main.clone();
        let compiled = self
            .result
            .as_ref()
            .filter(|result| result.revision == self.revision)
            .and_then(|result| result.document.clone())
            .or_else(|| {
                if query != Query::Complete {
                    return None;
                }
                let target = self.compile_target();
                let root = self.root_for(target);
                let path = self.path_for(target, &root);
                self.preview_target
                    .as_ref()
                    .filter(|key| key.0 == root && key.1 == path)?;
                self.preview.document.clone()
            });
        self.target = Some(target);
        self.token = self.token.wrapping_add(1);
        self.language_token.store(self.token, Ordering::Relaxed);
        self.hover_text = None;
        self.send(
            ctx,
            Job::Language(snapshot, compiled, path, offset, query, self.token),
        );
    }

    fn watch(&mut self) {
        let mut changed = false;
        for doc in &mut self.docs {
            let Some(path) = &doc.path else { continue };
            if stamp(path) != doc.stamp {
                changed |= reconcile_disk(doc);
            }
        }
        for (path, previous) in &mut self.stamps {
            let now = stamp(path);
            if now != *previous {
                changed = true;
                *previous = now;
            }
        }
        if changed {
            self.invalidate(true);
        }
    }

    fn recover(&mut self, ctx: &egui::Context) {
        if !self.docs.iter().any(Document::dirty) {
            self.recovery.clear();
            return;
        }
        if self.recovery.busy() {
            let delay = Duration::from_millis(250);
            self.recovery_due = Some(Instant::now() + delay);
            ctx.request_repaint_after(delay);
            return;
        }
        let snapshot = Recovery {
            project: self.project.clone(),
            main: self.main,
            active: self.active,
            docs: self.docs.clone(),
        };
        if let Err(error) = self.recovery.save(snapshot, ctx.clone()) {
            self.status = format!("Recovery: {error}");
        }
    }
    fn action(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::New => self.add(None, String::new()),
            Action::Open => {
                if let Some(paths) = rfd::FileDialog::new()
                    .add_filter("Typst document", &["typ"])
                    .pick_files()
                {
                    for path in paths {
                        self.open(path);
                    }
                }
            }
            Action::OpenProject => {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    self.open(path);
                }
            }
            Action::Save => {
                self.save(self.active, false);
            }
            Action::SaveAs => {
                self.save(self.active, true);
            }
            Action::Close => self.request_close(self.current().id),
            Action::NextTab => self.switch((self.active + 1) % self.docs.len()),
            Action::Find => self.open_tool(Tool::Find),
            Action::Replace => self.open_tool(Tool::Replace),
            Action::Go => self.open_tool(Tool::Go),
            Action::Settings => self.open_tool(Tool::Settings),
            Action::Symbols => self.open_tool(Tool::Symbols),
            Action::Quick => {
                self.quick_files = quick_files(&self.root_for(self.current()));
                self.open_tool(Tool::Quick);
            }
            Action::Complete => {
                let cursor = self.editor().cursor;
                self.request_language(ctx, Query::Complete, cursor);
            }
            Action::Definition => {
                let cursor = self.editor().cursor;
                self.request_language(ctx, Query::Definition, cursor);
            }
            Action::Compile => self.compile(ctx, true),
            Action::Export => {
                let doc = self.compile_target();
                let name = Path::new(doc.title()).with_extension("pdf");
                if let Some(mut path) = rfd::FileDialog::new()
                    .add_filter("PDF", &["pdf"])
                    .set_directory(self.root_for(doc))
                    .set_file_name(name.to_string_lossy())
                    .save_file()
                {
                    if path.extension().is_none() {
                        path.set_extension("pdf");
                    }
                    if path.exists() {
                        self.confirm = Some(Confirm::Overwrite(path));
                    } else {
                        self.export(ctx, path);
                    }
                }
            }
            Action::Undo | Action::Redo => {
                let id = Id::unique(("source", self.current().id));
                ctx.memory_mut(|m| m.request_focus(id));
                ctx.input_mut(|input| {
                    input.events.push(egui::Event::Key {
                        key: Key::Z,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: if action == Action::Undo {
                            Modifiers::COMMAND
                        } else {
                            Modifiers::COMMAND.plus(Modifiers::SHIFT)
                        },
                    })
                });
            }
        }
    }

    fn request_close(&mut self, id: u64) {
        if self.docs.iter().any(|doc| doc.id == id && doc.dirty()) {
            self.confirm = Some(Confirm::Tab(id));
        } else {
            self.close(id);
        }
    }

    fn open_tool(&mut self, tool: Tool) {
        self.tool = Some(tool);
        self.focus_tool = true;
    }

    fn menu(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                for (label, action) in [
                    ("New", Action::New),
                    ("Open files…", Action::Open),
                    ("Open project…", Action::OpenProject),
                    ("Save", Action::Save),
                    ("Save as…", Action::SaveAs),
                    ("Export PDF…", Action::Export),
                    ("Close tab", Action::Close),
                ] {
                    if ui.button(label).clicked() {
                        ui.close();
                        self.action(ui.ctx(), action);
                    }
                }
                ui.menu_button("Recent files", |ui| {
                    for path in self.config.recent_files.clone() {
                        if ui.button(path.display().to_string()).clicked() {
                            ui.close();
                            self.open(path);
                        }
                    }
                });
                ui.menu_button("Recent projects", |ui| {
                    for path in self.config.recent_projects.clone() {
                        if ui.button(path.display().to_string()).clicked() {
                            ui.close();
                            self.open(path);
                        }
                    }
                });
            });
            ui.menu_button("Edit", |ui| {
                for (label, action) in [
                    ("Undo", Action::Undo),
                    ("Redo", Action::Redo),
                    ("Find", Action::Find),
                    ("Replace", Action::Replace),
                    ("Go to line", Action::Go),
                    ("Complete", Action::Complete),
                    ("Go to definition", Action::Definition),
                ] {
                    if ui.button(label).clicked() {
                        ui.close();
                        self.action(ui.ctx(), action);
                    }
                }
            });
            ui.menu_button("View", |ui| {
                ui.checkbox(&mut self.config.explorer, "Explorer");
                ui.checkbox(&mut self.config.preview, "Preview");
                ui.checkbox(&mut self.show_diagnostics, "Diagnostics");
                if ui.button("Settings…").clicked() {
                    ui.close();
                    self.open_tool(Tool::Settings);
                }
            });
            ui.menu_button("Document", |ui| {
                if ui.button("Compile").clicked() {
                    ui.close();
                    self.action(ui.ctx(), Action::Compile);
                }
                if ui.button("Symbols").clicked() {
                    ui.close();
                    self.action(ui.ctx(), Action::Symbols);
                }
                if ui.button("Set current tab as main").clicked() {
                    self.main = Some(self.current().id);
                    self.invalidate(true);
                    ui.close();
                }
                if ui.button("Compile active tab").clicked() {
                    self.main = None;
                    self.invalidate(true);
                    ui.close();
                }
            });
        });
    }

    fn tabs(&mut self, ui: &mut Ui) {
        let mut clicked = None;
        let mut close = None;
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, doc) in self.docs.iter().enumerate() {
                    let dirty = if doc.dirty() { " ●" } else { "" };
                    let main = if self.main == Some(doc.id) {
                        " [main]"
                    } else {
                        ""
                    };
                    if ui
                        .selectable_label(i == self.active, format!("{}{main}{dirty}", doc.title()))
                        .clicked()
                    {
                        clicked = Some(i);
                    }
                    if ui.small_button("×").on_hover_text("Close tab").clicked() {
                        close = Some(doc.id);
                    }
                    ui.separator();
                }
                if ui.small_button("+").on_hover_text("New document").clicked() {
                    clicked = Some(self.docs.len());
                }
            })
        });
        if let Some(index) = clicked {
            if index == self.docs.len() {
                self.add(None, String::new());
            } else {
                self.switch(index);
            }
        }
        if let Some(id) = close {
            self.request_close(id);
        }
        if self.current().changed_on_disk {
            ui.horizontal(|ui| {
                ui.label("File changed on disk");
                if ui.button("Reload from disk").clicked()
                    && let Some(path) = self.current().path.clone()
                {
                    match fs::read_to_string(&path) {
                        Ok(text) => {
                            let id = self.current().id;
                            self.docs[self.active] = Document::new(id, Some(path), text);
                            self.editors.remove(&id);
                            self.invalidate(true);
                        }
                        Err(error) => self.status = error.to_string(),
                    }
                }
                if ui.button("Keep edits").clicked() {
                    self.status =
                        "Saving these edits will ask before overwriting the disk version".into();
                }
            });
        }
    }

    fn explorer(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.strong("Explorer");
            if ui.small_button("Open…").clicked() {
                self.action(ui.ctx(), Action::OpenProject);
            }
            if ui.small_button("Refresh").clicked() {
                self.folders.clear();
            }
        });
        let root = self.root_for(self.current());
        ui.label(
            root.file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy(),
        )
        .on_hover_text(root.display().to_string());
        if ui.small_button("New file").clicked() {
            self.project_edit = Some((root.clone(), "New file", "untitled.typ".into()));
        }
        if ui.small_button("New folder").clicked() {
            self.project_edit = Some((root.clone(), "New folder", String::new()));
        }
        egui::ScrollArea::vertical().show(ui, |ui| self.tree(ui, &root));
    }

    fn tree(&mut self, ui: &mut Ui, dir: &Path) {
        let entries = self
            .folders
            .entry(dir.to_path_buf())
            .or_insert_with(|| read_folder(dir))
            .clone();
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                ui.label(error);
                return;
            }
        };
        for (path, directory) in entries {
            let label = path.file_name().unwrap_or_default().to_string_lossy();
            if directory {
                let item = egui::CollapsingHeader::new(label)
                    .id_salt(&path)
                    .show(ui, |ui| self.tree(ui, &path));
                item.header_response
                    .context_menu(|ui| self.path_menu(ui, &path, true));
            } else {
                let response =
                    ui.selectable_label(self.current().path.as_ref() == Some(&path), label);
                if response.clicked()
                    && path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("typ"))
                {
                    self.open(path.clone());
                }
                response.context_menu(|ui| self.path_menu(ui, &path, false));
            }
        }
    }

    fn path_menu(&mut self, ui: &mut Ui, path: &Path, directory: bool) {
        for label in if directory {
            &["New file", "New folder", "Rename", "Delete"][..]
        } else {
            &["Rename", "Delete"][..]
        } {
            if ui.button(*label).clicked() {
                if *label == "Delete" {
                    self.confirm = Some(Confirm::Delete(path.to_owned()));
                } else {
                    let value = if *label == "Rename" {
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    } else if *label == "New file" {
                        "untitled.typ".into()
                    } else {
                        String::new()
                    };
                    self.project_edit = Some((path.to_owned(), label, value));
                }
                ui.close();
            }
        }
    }

    fn edit_project(&mut self, ctx: &egui::Context) {
        let Some((path, action, mut name)) = self.project_edit.take() else {
            return;
        };
        let mut accept = false;
        let mut cancel = false;
        egui::Window::new(action)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                let field = ui.text_edit_singleline(&mut name);
                accept = ui.button("Apply").clicked()
                    || (field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
                cancel = ui.button("Cancel").clicked();
            });
        if cancel {
            return;
        }
        if !accept {
            self.project_edit = Some((path, action, name));
            return;
        }
        let name = name.trim();
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
            self.status = "Enter a single valid file or folder name".into();
            self.project_edit = Some((path, action, name.to_owned()));
            return;
        }
        let result = match action {
            "New file" => {
                let file = path.join(name);
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&file)
                    .map(|_| {
                        if file
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("typ"))
                        {
                            self.open(file);
                        }
                    })
            }
            "New folder" => fs::create_dir(path.join(name)),
            _ => {
                let new = path.with_file_name(name);
                if new.exists() {
                    self.status = "The destination already exists".into();
                    return;
                }
                fs::rename(&path, &new).map(|()| {
                    for doc in &mut self.docs {
                        if let Some(suffix) =
                            doc.path.as_deref().and_then(|p| p.strip_prefix(&path).ok())
                        {
                            doc.path = Some(if suffix.as_os_str().is_empty() {
                                new.clone()
                            } else {
                                new.join(suffix)
                            });
                        }
                    }
                })
            }
        };
        self.status = result.map_or_else(|e| e.to_string(), |()| "Project updated".into());
        self.folders.clear();
        self.invalidate(true);
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        let Some(confirmation) = self.confirm.take() else {
            return;
        };
        let mut choice = None;
        let message = match &confirmation {
            Confirm::Tab(_) | Confirm::Exit => "Save unsaved changes?".into(),
            Confirm::Delete(path) => format!(
                "Permanently delete {}? Only empty directories can be deleted.",
                path.display()
            ),
            Confirm::Overwrite(path) => format!("Replace {}?", path.display()),
        };
        let modal = egui::Modal::new(Id::unique("confirmation")).show(ctx, |ui| {
            ui.label(message);
            ui.horizontal(|ui| {
                let options = match confirmation {
                    Confirm::Tab(_) | Confirm::Exit => &["Save", "Discard", "Cancel"][..],
                    Confirm::Delete(_) => &["Delete", "Cancel"][..],
                    Confirm::Overwrite(_) => &["Replace", "Cancel"][..],
                };
                for label in options {
                    if ui.button(*label).clicked() {
                        choice = Some(*label);
                    }
                }
            });
        });
        if modal.should_close() || choice == Some("Cancel") {
            return;
        }
        let Some(choice) = choice else {
            self.confirm = Some(confirmation);
            return;
        };
        match confirmation {
            Confirm::Tab(id) => {
                if choice == "Discard"
                    || self
                        .docs
                        .iter()
                        .position(|d| d.id == id)
                        .is_some_and(|i| self.save(i, false))
                {
                    self.close(id);
                }
            }
            Confirm::Exit => {
                if choice == "Save" {
                    for index in 0..self.docs.len() {
                        if self.docs[index].dirty() && !self.save(index, false) {
                            return;
                        }
                    }
                }
                self.exit = true;
                self.finish_close(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Confirm::Delete(path) => {
                let result = if path.is_dir() {
                    fs::remove_dir(&path)
                } else {
                    fs::remove_file(&path)
                };
                match result {
                    Ok(()) => {
                        for doc in &mut self.docs {
                            if doc.path.as_ref() == Some(&path) {
                                doc.path = None;
                                doc.saved.clear();
                            }
                        }
                        self.folders.clear();
                        self.invalidate(true);
                        self.status = "Deleted".into();
                    }
                    Err(error) => self.status = error.to_string(),
                }
            }
            Confirm::Overwrite(path) => self.export(ctx, path),
        }
    }

    fn tools(&mut self, ctx: &egui::Context) {
        let Some(tool) = self.tool else { return };
        let mut open = true;
        let title = match tool {
            Tool::Find => "Find",
            Tool::Replace => "Replace",
            Tool::Go => "Go to line",
            Tool::Quick => "Quick open",
            Tool::Settings => "Settings",
            Tool::Symbols => "Document symbols",
        };
        egui::Window::new(title)
            .open(&mut open)
            .show(ctx, |ui| match tool {
                Tool::Settings => self.settings(ui),
                Tool::Find | Tool::Replace => {
                    let field =
                        ui.add(egui::TextEdit::singleline(&mut self.needle).hint_text("Find text"));
                    if std::mem::take(&mut self.focus_tool) {
                        field.request_focus();
                    }
                    let find = ui.button("Find next").clicked()
                        || (field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
                    if tool == Tool::Replace {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.replacement)
                                .hint_text("Replace with"),
                        );
                        if ui.button("Replace next").clicked() {
                            self.find(true);
                            self.tool = None;
                        }
                        if ui.button("Replace all").clicked() && !self.needle.is_empty() {
                            let text = self.current().text.replace(&self.needle, &self.replacement);
                            if text != self.current().text {
                                self.docs[self.active].text = text;
                                self.invalidate(true);
                            }
                        }
                    }
                    if find {
                        self.find(false);
                        self.tool = None;
                    }
                }
                Tool::Go => {
                    let max_line = self.current().text.lines().count().max(1);
                    let field = ui.add(
                        egui::DragValue::new(&mut self.line)
                            .range(1..=max_line)
                            .prefix("Line "),
                    );
                    if std::mem::take(&mut self.focus_tool) {
                        field.request_focus();
                    }
                    if ui.button("Go").clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                        let offset = if self.line == 1 {
                            0
                        } else {
                            self.current()
                                .text
                                .match_indices('\n')
                                .nth(self.line - 2)
                                .map_or(self.current().text.len(), |(i, _)| i + 1)
                        };
                        self.editor().selection = Some(offset..offset);
                        self.tool = None;
                    }
                }
                Tool::Quick => {
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut self.needle).hint_text("Filter files"),
                    );
                    if std::mem::take(&mut self.focus_tool) {
                        field.request_focus();
                    }
                    let search = self.needle.to_lowercase();
                    let root = self.root_for(self.current());
                    let mut selected = None;
                    egui::ScrollArea::vertical()
                        .max_height(360.)
                        .show(ui, |ui| {
                            for (i, path) in self
                                .quick_files
                                .iter()
                                .filter(|p| p.to_string_lossy().to_lowercase().contains(&search))
                                .enumerate()
                            {
                                let name = path
                                    .strip_prefix(&root)
                                    .unwrap_or(path)
                                    .display()
                                    .to_string();
                                if ui.button(name).clicked()
                                    || (i == 0
                                        && field.lost_focus()
                                        && ui.input(|i| i.key_pressed(Key::Enter)))
                                {
                                    selected = Some(path.clone());
                                    break;
                                }
                            }
                        });
                    if let Some(path) = selected {
                        self.open(path);
                        self.tool = None;
                    }
                }
                Tool::Symbols => {
                    let mut goto = None;
                    let source = self.current();
                    let tree = typst_syntax::parse(&source.text);
                    egui::ScrollArea::vertical()
                        .max_height(360.)
                        .show(ui, |ui| {
                            symbols(
                                ui,
                                typst_syntax::LinkedNode::new(&tree),
                                &source.text,
                                &mut goto,
                            );
                        });
                    if let Some(offset) = goto {
                        self.editor().selection = Some(offset..offset);
                        self.tool = None;
                    }
                }
            });
        if !open || ctx.input(|input| input.key_pressed(Key::Escape)) {
            self.tool = None;
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        let before = self.config.clone();
        ui.horizontal(|ui| {
            ui.label("Editor font file");
            ui.text_edit_singleline(&mut self.config.font);
            if ui.button("Browse…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Font", &["ttf", "otf"])
                    .pick_file()
            {
                self.config.font = path.to_string_lossy().into_owned();
            }
        });
        ui.add(egui::Slider::new(&mut self.config.font_size, 9.0..=36.0).text("Font size"));
        ui.add(egui::Slider::new(&mut self.config.tab_size, 1..=8).text("Indent width"));
        ui.checkbox(&mut self.config.spaces, "Indent with spaces");
        ui.checkbox(&mut self.config.wrap, "Wrap lines");
        ui.checkbox(&mut self.config.autosave, "Automatically save named files");
        ui.checkbox(&mut self.config.auto_compile, "Compile automatically");
        ui.add(
            egui::Slider::new(&mut self.config.debounce_ms, 50..=2000).text("Compile delay (ms)"),
        );
        ui.add(egui::Slider::new(&mut self.config.zoom, 0.2..=4.).text("Preview zoom"));
        ui.checkbox(&mut self.config.dark, "Dark theme");
        ui.checkbox(&mut self.config.explorer, "Show explorer");
        ui.checkbox(&mut self.config.preview, "Show preview");
        ui.checkbox(&mut self.config.language, "Language analysis");
        if before.dark != self.config.dark {
            let mut visuals = if self.config.dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            };
            visuals.text_cursor.blink = false;
            ui.ctx().set_visuals(visuals);
        }
        if before.zoom != self.config.zoom {
            self.preview.manual_zoom();
        }
        if before.auto_compile != self.config.auto_compile {
            self.invalidate(false);
        }
        if ui.button("Save settings").clicked() {
            crate::editor::load_fonts(ui.ctx(), &self.config.font);
            self.editors.clear();
            self.status = self
                .config
                .save()
                .map_or_else(|e| e, |()| "Settings saved".into());
        }
    }

    fn find(&mut self, replace: bool) {
        if self.needle.is_empty() {
            return;
        }
        let cursor = self.editor().cursor;
        let text = &self.current().text;
        let offset = text
            .get(cursor..)
            .and_then(|s| s.find(&self.needle).map(|i| i + cursor))
            .or_else(|| text.find(&self.needle));
        let Some(start) = offset else {
            self.status = "No match".into();
            return;
        };
        let mut end = start + self.needle.len();
        if replace {
            self.docs[self.active]
                .text
                .replace_range(start..end, &self.replacement);
            end = start + self.replacement.len();
            self.invalidate(true);
        }
        self.editor().selection = Some(start..end);
    }

    fn completion_ui(&mut self, ctx: &egui::Context) {
        let anchor = self.editor().anchor;
        let Some(completion) = &mut self.completion else {
            return;
        };
        let mut apply = false;
        let mut dismiss = false;
        ctx.input_mut(|input| {
            if input.consume_key(Modifiers::NONE, Key::Escape) {
                dismiss = true;
            }
            if !completion.items.is_empty() && input.consume_key(Modifiers::NONE, Key::ArrowDown) {
                completion.selected = (completion.selected + 1) % completion.items.len();
            }
            if !completion.items.is_empty() && input.consume_key(Modifiers::NONE, Key::ArrowUp) {
                completion.selected =
                    (completion.selected + completion.items.len() - 1) % completion.items.len();
            }
            apply = !completion.items.is_empty()
                && (input.consume_key(Modifiers::NONE, Key::Enter)
                    || input.consume_key(Modifiers::NONE, Key::Tab));
        });
        if dismiss {
            self.target = None;
            self.completion = None;
            self.target = None;
            return;
        }
        egui::Area::new(Id::unique("completion"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(210.)
                        .show(ui, |ui| {
                            for (i, item) in completion.items.iter().enumerate() {
                                let response = ui.selectable_label(
                                    completion.selected == i,
                                    format!("{:?}   {}", item.kind, item.label),
                                );
                                if response.clicked() {
                                    completion.selected = i;
                                    apply = true;
                                }
                            }
                        });
                    if let Some(signature) = &completion.signature {
                        ui.monospace(signature);
                    }
                    if let Some(detail) = completion
                        .items
                        .get(completion.selected)
                        .and_then(|item| item.detail.as_ref())
                    {
                        ui.add(egui::Label::new(detail.as_str()).wrap());
                    }
                });
            });
        if apply && let Some(completion) = self.completion.take() {
            let item = &completion.items[completion.selected];
            let (insertion, placeholder) =
                expand_snippet(item.apply.as_deref().unwrap_or(item.label.as_str()));
            let text = &mut self.docs[self.active].text;
            let range = completion.start..completion.end;
            if text.get(range.clone()).is_some() {
                text.replace_range(range, &insertion);
                self.invalidate(true);
                self.editor().selection =
                    Some(completion.start + placeholder.start..completion.start + placeholder.end);
            }
        }
    }

    fn diagnostics(&mut self, ui: &mut Ui) {
        let Some(result) = &self.result else { return };
        let mut navigation = None;
        ui.horizontal(|ui| {
            ui.strong(if result.revision == self.revision {
                "Diagnostics"
            } else {
                "Diagnostics from previous compilation"
            });
            if ui.small_button("×").clicked() {
                self.show_diagnostics = false;
            }
        });
        egui::ScrollArea::vertical().show(ui, |ui| {
            for diagnostic in &result.diagnostics {
                if let Some((path, byte, line)) = &diagnostic.location {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    if ui
                        .button(format!("{name}:{line}  {}", diagnostic.message))
                        .clicked()
                    {
                        navigation = Some((path.clone(), *byte));
                    }
                } else {
                    ui.label(&diagnostic.message);
                }
            }
        });
        if let Some((path, byte)) = navigation {
            self.navigate(path, byte);
        }
    }
    fn status_bar(&mut self, ui: &mut Ui) {
        let editor = self.editors.get(&self.current().id);
        ui.horizontal_wrapped(|ui| {
            let text = if self.compiling.is_some() {
                "Compiling…".into()
            } else if self.deadline.is_some() {
                "Compile pending".into()
            } else if let Some(result) = &self.result
                && result.revision == self.revision
            {
                let status = if result.document.is_some() {
                    "Compiled"
                } else {
                    "Compilation failed"
                };
                format!(
                    "{status} · {} ms · {} diagnostics",
                    result.elapsed_ms,
                    result.diagnostics.len()
                )
            } else {
                "Ready".into()
            };
            if ui.button(text).clicked() {
                self.show_diagnostics = !self.show_diagnostics;
            }
            if let Some(editor) = editor {
                ui.separator();
                ui.label(format!(
                    "Ln {}, Col {}  ·  {} chars  ·  {} words",
                    editor.line, editor.column, editor.chars, editor.words
                ));
            }
            ui.separator();
            ui.label("UTF-8  ·  Typst");
            if self.config.preview {
                ui.label(format!("{:.0}%", self.config.zoom * 100.));
            }
            if self.status != "Ready" {
                ui.separator();
                ui.label(&self.status);
            }
        });
    }
}

impl FolioApp {
    fn finish_close(&mut self, ctx: &egui::Context) {
        ctx.input(|input| {
            if let Some(rect) = input.viewport().inner_rect {
                self.config.window_size = [rect.width(), rect.height()];
            }
            if let Some(rect) = input.viewport().outer_rect {
                self.config.window_pos = Some([rect.min.x, rect.min.y]);
            }
        });
        let _ = self.config.save();
        self.recovery.clear();
    }

    fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        if self.font_ready.swap(false, Ordering::Relaxed) {
            self.editors.clear();
        }
        self.events(&ctx);
        if let Some(error) = self.recovery.poll() {
            self.status = format!("Recovery: {error}");
        }
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.exit && self.docs.iter().any(Document::dirty) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm = Some(Confirm::Exit);
        } else if close_requested {
            self.finish_close(&ctx);
        }

        let title = format!(
            "Folio — {}{}",
            self.current().title(),
            if self.current().dirty() { " *" } else { "" }
        );
        if self.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        if self.confirm.is_none() {
            let ime = ctx.input(|i| {
                i.events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Ime(_)))
            }) || self.editor().ime;
            if !ime {
                for &(mods, key, action) in KEYS {
                    if ctx.input_mut(|i| i.consume_key(mods, key)) {
                        self.action(&ctx, action);
                    }
                }
            }
            self.completion_ui(&ctx);
        }

        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.show_diagnostics {
            egui::Panel::bottom("diagnostics")
                .default_size(110.)
                .resizable(true)
                .show(ui, |ui| self.diagnostics(ui));
        }
        if self.config.explorer {
            egui::Panel::left("explorer")
                .resizable(true)
                .default_size(194.)
                .min_size(126.)
                .show(ui, |ui| self.explorer(ui));
        }
        if self.config.preview {
            egui::Panel::right("preview")
                .resizable(true)
                .default_size(410.)
                .min_size(155.)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong("Preview");
                        ui.checkbox(&mut self.config.auto_compile, "Auto");
                    });
                    if let Some(job) = self.preview.show(ui, &mut self.config.zoom) {
                        if !self.send(&ctx, job) {
                            self.preview.pending = None;
                        }
                    } else if self.preview.document.is_none() {
                        ui.weak("Preview appears after compilation.");
                    }
                });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            self.tabs(ui);
            ui.separator();
            if std::mem::take(&mut self.focus_editor) {
                ctx.memory_mut(|m| m.request_focus(Id::unique(("source", self.current().id))));
            }
            let doc = &mut self.docs[self.active];
            let editor = self.editors.entry(doc.id).or_default();
            editor.show(ui, doc, &self.config);
        });

        let (changed, cursor, hover, ime) = {
            let editor = self.editor();
            (editor.changed, editor.cursor, editor.hover, editor.ime)
        };
        let blocked = self.tool.is_some() || self.confirm.is_some();
        if !changed
            && self
                .target
                .is_some_and(|target| target.query != Query::Hover && target.offset != cursor)
        {
            self.target = None;
            self.completion = None;
            self.hover_text = None;
            self.token = self.token.wrapping_add(1);
            self.language_token.store(self.token, Ordering::Relaxed);
        }
        if changed {
            let recomplete = self.completion.is_some()
                || self
                    .target
                    .is_some_and(|target| target.query == Query::Complete);
            self.invalidate(true);
            if !ime
                && !blocked
                && (recomplete || self.current().text[..cursor].ends_with(['#', '@', '.', '(']))
            {
                self.request_language(&ctx, Query::Complete, cursor);
            }
        } else if !blocked
            && self.completion.is_none()
            && self.config.language
            && !self
                .target
                .is_some_and(|target| target.query == Query::Complete && target.offset == cursor)
        {
            let hovered = hover.map(|offset| QueryTarget {
                doc: self.current().id,
                offset,
                query: Query::Hover,
            });
            if hovered != self.target.filter(|target| target.query == Query::Hover)
                && self
                    .target
                    .is_none_or(|target| target.query == Query::Hover)
            {
                self.target = hovered;
                self.token = self.token.wrapping_add(1);
                self.language_token.store(self.token, Ordering::Relaxed);
                self.hover_text = None;
                self.hover_due = hovered.map(|_| now + Duration::from_millis(450));
            }
        }
        if let Some(due) = self.hover_due {
            if due <= now {
                self.hover_due = None;
                if let Some(target) = self.target
                    && !blocked
                {
                    self.request_language(&ctx, Query::Hover, target.offset);
                }
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if let Some(text) = &self.hover_text
            && hover == self.target.map(|target| target.offset)
            && let Some(pos) = ctx.pointer_hover_pos()
        {
            egui::Area::new(Id::unique("documentation"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .fixed_pos(pos + egui::vec2(12., 18.))
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(380.);
                        ui.label(text);
                    });
                });
        }
        self.tools(&ctx);
        self.edit_project(&ctx);
        self.confirm(&ctx);

        if !self.font_loaded {
            self.font_loaded = true;
            let font = self.config.font.clone();
            let context = ctx.clone();
            let ready = self.font_ready.clone();
            let _ = std::thread::Builder::new()
                .name("folio-editor-fonts".into())
                .spawn(move || {
                    crate::editor::load_fonts(&context, &font);
                    ready.store(true, Ordering::Relaxed);
                    context.request_repaint();
                });
        }
        if self.config.auto_compile
            && self.deadline.is_none()
            && self.compiling.is_none()
            && self
                .result
                .as_ref()
                .is_none_or(|r| r.revision != self.revision)
        {
            self.deadline = Some(now + Duration::from_millis(self.config.debounce_ms));
        }
        if !self.config.auto_compile && self.export.is_none() {
            self.deadline = None;
        }
        if !ime
            && let Some(due) = self.deadline
            && self.compiling.is_none()
        {
            if due <= now {
                self.compile(&ctx, false);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }

        let watching = self.docs.iter().any(|d| d.path.is_some()) || !self.stamps.is_empty();
        if watching {
            let due = self.last_watch + Duration::from_secs(2);
            if due <= now {
                self.watch();
                self.last_watch = now;
            }
            ctx.request_repaint_after(self.last_watch + Duration::from_secs(2) - now);
        }
        if !ime && let Some(due) = self.recovery_due {
            if due <= now {
                self.recovery_due = None;
                if self.config.autosave {
                    for index in 0..self.docs.len() {
                        let doc = &self.docs[index];
                        if doc.dirty()
                            && !doc.changed_on_disk
                            && let Some(path) = doc.path.clone()
                            && stamp(&path) == doc.stamp
                            && let Err(error) = self.docs[index].save(path)
                        {
                            self.status = error.to_string();
                        }
                    }
                }
                self.recover(&ctx);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
    }
}

impl eframe::App for FolioApp {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.draw(ui);
    }
}

fn reconcile_disk(doc: &mut Document) -> bool {
    let Some(path) = &doc.path else { return false };
    let previous = doc.changed_on_disk;
    let now = stamp(path);
    match fs::read_to_string(path) {
        Ok(text) if text == doc.saved => {
            doc.stamp = now;
            doc.changed_on_disk = false;
            false
        }
        Ok(text) if !doc.dirty() => {
            doc.saved.clone_from(&text);
            doc.text = text;
            doc.stamp = now;
            doc.changed_on_disk = false;
            true
        }
        _ => {
            doc.changed_on_disk = true;
            !previous
        }
    }
}

fn stamp(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn remember(paths: &mut Vec<PathBuf>, path: &Path) {
    paths.retain(|p| p != path);
    paths.insert(0, path.to_owned());
    paths.truncate(12);
}

fn read_folder(dir: &Path) -> Result<Vec<(PathBuf, bool)>, String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                return None;
            }
            Some((entry.path(), entry.file_type().ok()?.is_dir()))
        })
        .collect();
    entries.sort_by(|(a, ad), (b, bd)| bd.cmp(ad).then_with(|| a.cmp(b)));
    Ok(entries)
}

fn quick_files(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_owned()];
    let mut files = Vec::new();
    let mut scanned = 0;
    while let Some(dir) = dirs.pop() {
        for (path, is_dir) in read_folder(&dir).unwrap_or_default() {
            scanned += 1;
            if scanned > 5000 {
                return files;
            }
            if is_dir {
                dirs.push(path);
            } else if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("typ"))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn symbols(ui: &mut Ui, node: typst_syntax::LinkedNode<'_>, text: &str, goto: &mut Option<usize>) {
    use typst_syntax::SyntaxKind;
    if matches!(
        node.kind(),
        SyntaxKind::Heading | SyntaxKind::LetBinding | SyntaxKind::Label
    ) {
        let range = node.range();
        if let Some(line) = text.get(range.clone()).and_then(|s| s.lines().next())
            && ui
                .button(line.chars().take(110).collect::<String>())
                .clicked()
        {
            *goto = Some(range.start);
        }
    }
    for child in node.children() {
        symbols(ui, child, text, goto);
    }
}

fn expand_snippet(snippet: &str) -> (String, std::ops::Range<usize>) {
    let mut rest = snippet;
    let mut text = String::new();
    let mut first = None;
    while let Some((prefix, after)) = rest.split_once("${") {
        let Some((placeholder, next)) = after.split_once('}') else {
            break;
        };
        text.push_str(prefix);
        let start = text.len();
        text.push_str(placeholder);
        first.get_or_insert(start..text.len());
        rest = next;
    }
    text.push_str(rest);
    let end = text.len();
    (text, first.unwrap_or(end..end))
}

#[cfg(test)]
mod tests {
    #[test]
    fn snippet_selection_uses_utf8_bytes() {
        let (text, selection) = super::expand_snippet("한(${글}, ${})");
        assert_eq!(text, "한(글, )");
        assert_eq!(&text[selection], "글");
    }

    #[test]
    fn stale_compilation_is_discarded() {
        use super::*;
        let mut app = FolioApp::empty(Config::default());
        app.add(None, "new".into());
        let (send_job, _) = mpsc::channel();
        let (send_event, receive_event) = mpsc::channel();
        app.worker = Some((send_job, receive_event));
        send_event
            .send(Event::Compiled(Compilation {
                revision: app.revision - 1,
                document: None,
                diagnostics: Vec::new(),
                elapsed_ms: 2,
                page_keys: Vec::new(),
                dependencies: Vec::new(),
            }))
            .unwrap();
        app.events(&egui::Context::default());
        assert!(app.result.is_none());
        assert!(!app.show_diagnostics);
    }

    #[test]
    fn worker_exits_after_sender_is_dropped() {
        let (send, receive) = crate::compiler::spawn(
            eframe::egui::Context::default(),
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        )
        .unwrap();
        drop(send);
        assert!(matches!(
            receive.recv_timeout(std::time::Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn editor_frame_accepts_unicode_input() {
        use super::*;
        let config = Config {
            auto_compile: false,
            ..Config::default()
        };
        let mut app = FolioApp::empty(config);
        app.font_loaded = true;
        app.add(None, String::new());
        let ctx = egui::Context::default();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| app.draw(ui));
        frame.textures_delta.clear();
        assert!(!frame.shapes.is_empty());
        ctx.memory_mut(|memory| memory.request_focus(Id::unique(("source", app.current().id))));
        let input = egui::RawInput {
            events: vec![egui::Event::Text("한글🌱".into())],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.draw(ui)).textures_delta.clear();
        assert_eq!(app.current().text, "한글🌱");
        assert_eq!(app.editor().column, 4);
    }
}
