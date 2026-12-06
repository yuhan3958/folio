use std::{
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
};

use eframe::egui::Context;
use serde::{Deserialize, Serialize};

use crate::{
    config,
    document::{Document, write_atomic_with},
};

#[derive(Serialize, Deserialize)]
pub struct Recovery {
    pub project: Option<PathBuf>,
    pub main: Option<u64>,
    pub active: usize,
    pub docs: Vec<Document>,
}

#[derive(Default)]
pub struct RecoveryWriter {
    generation: Arc<Mutex<u64>>,
    result: Option<mpsc::Receiver<Result<(), String>>>,
}

impl RecoveryWriter {
    pub fn load() -> Option<Recovery> {
        let text = fs::read_to_string(Self::path()).ok()?;
        toml::from_str(&text).ok()
    }

    fn path() -> PathBuf {
        config::data_dir().join("recovery.toml")
    }

    pub fn busy(&self) -> bool {
        self.result.is_some()
    }

    pub fn poll(&mut self) -> Option<String> {
        let outcome = match self.result.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("Recovery worker disconnected".into()),
        };
        self.result = None;
        outcome.err()
    }

    pub fn save(&mut self, snapshot: Recovery, ctx: Context) -> io::Result<()> {
        let (send, receive) = mpsc::channel();
        let generation = self.generation.clone();
        let revision = *generation.lock().unwrap_or_else(|e| e.into_inner());
        std::thread::Builder::new()
            .name("folio-recovery".into())
            .spawn(move || {
                let result = toml::to_string(&snapshot)
                    .map_err(|e| e.to_string())
                    .and_then(|text| {
                        let dir = config::data_dir();
                        fs::create_dir_all(&dir)
                            .and_then(|()| {
                                write_atomic_with(&Self::path(), text.as_bytes(), |from, to| {
                                    let current =
                                        generation.lock().unwrap_or_else(|e| e.into_inner());
                                    if *current == revision {
                                        fs::rename(from, to)
                                    } else {
                                        fs::remove_file(from)
                                    }
                                })
                            })
                            .map_err(|e| e.to_string())
                    });
                let _ = send.send(result);
                ctx.request_repaint();
            })?;
        self.result = Some(receive);
        Ok(())
    }

    pub fn clear(&self) {
        let mut revision = self.generation.lock().unwrap_or_else(|e| e.into_inner());
        *revision = revision.wrapping_add(1);
        let _ = fs::remove_file(Self::path());
    }
}
