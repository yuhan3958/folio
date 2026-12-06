use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, time::SystemTime};

#[derive(Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: u64,
    pub path: Option<PathBuf>,
    pub text: String,
    pub saved: String,
    #[serde(skip)]
    pub stamp: Option<SystemTime>,
    #[serde(skip)]
    pub changed_on_disk: bool,
}

impl Document {
    pub fn new(id: u64, path: Option<PathBuf>, text: String) -> Self {
        let stamp = path
            .as_ref()
            .and_then(|p| fs::metadata(p).ok()?.modified().ok());
        Self {
            id,
            path,
            saved: text.clone(),
            text,
            stamp,
            changed_on_disk: false,
        }
    }

    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }

    pub fn save(&mut self, path: PathBuf) -> io::Result<()> {
        write_atomic(&path, self.text.as_bytes())?;
        self.path = Some(path);
        self.saved.clone_from(&self.text);
        self.stamp = self
            .path
            .as_ref()
            .and_then(|p| fs::metadata(p).ok()?.modified().ok());
        self.changed_on_disk = false;
        Ok(())
    }

    pub fn title(&self) -> &str {
        self.path
            .as_ref()
            .and_then(|p| p.file_name()?.to_str())
            .unwrap_or("Untitled.typ")
    }
}

pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with(path, bytes, |from, to| fs::rename(from, to))
}

pub fn write_atomic_with(
    path: &std::path::Path,
    bytes: &[u8],
    install: impl FnOnce(&std::path::Path, &std::path::Path) -> io::Result<()>,
) -> io::Result<()> {
    use std::{
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".folio-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| install(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub fn byte_at(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_offsets() {
        assert_eq!(byte_at("한🌱a", 2), 7);
        assert_eq!(byte_at("한🌱a", 3), 8);
    }
    #[test]
    fn tracks_saved_contents() {
        let mut doc = Document::new(1, None, "한".into());
        doc.text.push('글');
        assert!(doc.dirty());
        doc.text.pop();
        assert!(!doc.dirty());
    }

    #[test]
    fn saves_and_replaces_utf8_file() {
        let root = std::env::temp_dir().join(format!("folio-save-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("문서.typ");
        let mut doc = Document::new(7, None, String::new());
        doc.text.push_str("= 한글");
        doc.save(path.clone()).unwrap();
        doc.text.push_str("\n🌱");
        doc.save(path.clone()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "= 한글\n🌱");
        assert!(!doc.dirty());
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
