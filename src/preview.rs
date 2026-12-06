use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use eframe::egui::{self, Color32, Rect, TextureHandle, Ui};
use typst_layout::PagedDocument;

use crate::compiler::{Job, PageKey};

#[derive(Default, PartialEq, Eq)]
enum Fit {
    #[default]
    Width,
    Page,
    Manual,
}

#[derive(Default)]
pub struct Preview {
    pub document: Option<Arc<PagedDocument>>,
    keys: Vec<u128>,
    textures: HashMap<PageKey, TextureHandle>,
    failed: HashSet<PageKey>,
    pub pending: Option<PageKey>,
    fit: Fit,
    page: usize,
}

impl Preview {
    pub fn manual_zoom(&mut self) {
        self.fit = Fit::Manual;
    }
    pub fn set(&mut self, document: Arc<PagedDocument>, keys: Vec<u128>) {
        self.document = Some(document);
        self.keys = keys;
        self.failed.clear();
    }

    pub fn texture(
        &mut self,
        ctx: &egui::Context,
        key: PageKey,
        image: Result<egui::ColorImage, String>,
    ) -> Result<(), String> {
        self.pending = None;
        match image {
            Ok(image) => {
                self.textures.insert(
                    key,
                    ctx.load_texture("Typst page", image, egui::TextureOptions::LINEAR),
                );
                Ok(())
            }
            Err(error) => {
                self.failed.insert(key);
                Err(error)
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: &mut f32) -> Option<Job> {
        let doc = self.document.as_ref()?;
        let total = doc.pages().len();
        if total == 0 {
            return None;
        }
        self.page = self.page.clamp(1, total);
        let mut jump = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Width").clicked() {
                self.fit = Fit::Width;
            }
            if ui.button("Page").clicked() {
                self.fit = Fit::Page;
            }
            if ui.button("−").clicked() {
                *zoom = (*zoom / 1.15).max(0.2);
                self.fit = Fit::Manual;
            }
            if ui.button("+").clicked() {
                *zoom = (*zoom * 1.15).min(4.);
                self.fit = Fit::Manual;
            }
            let mut page = self.page;
            if ui
                .add(
                    egui::DragValue::new(&mut page)
                        .range(1..=total)
                        .suffix(format!(" / {total}")),
                )
                .changed()
            {
                jump = Some(page);
            }
        });
        let available = ui.available_size() - egui::vec2(24., 28.);
        let dpi = ui.ctx().pixels_per_point();
        let mut render = None;
        let mut keep = HashSet::new();
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                let start = ui.cursor().min;
                let visible = viewport.translate(start.to_vec2());
                let mut offset = 0.;
                let mut widest: f32 = 0.;
                let mut first = None;
                for (index, page) in doc.pages().iter().enumerate() {
                    let frame = page.frame.size();
                    let width = (frame.x.to_pt() as f32).max(1.);
                    let height = (frame.y.to_pt() as f32).max(1.);
                    let fit_width = available.x.max(40.) / width;
                    let scale = match self.fit {
                        Fit::Width => fit_width,
                        Fit::Page => fit_width.min(available.y.max(40.) / height),
                        Fit::Manual => *zoom,
                    }
                    .clamp(0.005, 8.);
                    let size = egui::vec2(width, height) * scale;
                    let x = start.x + ((available.x - size.x) / 2.).max(0.);
                    let rect = Rect::from_min_size(egui::pos2(x, start.y + offset), size);
                    offset += size.y + 29.;
                    widest = widest.max(size.x);
                    if jump == Some(index + 1) {
                        ui.scroll_to_rect(rect, Some(egui::Align::TOP));
                    }
                    if !visible.intersects(rect.expand(26.)) {
                        continue;
                    }
                    first.get_or_insert(index + 1);
                    let scale = ((scale * dpi * 16.).round().clamp(1., 128.)) as u16;
                    let key = PageKey(self.keys[index], scale);
                    if keep.len() < 12 {
                        keep.insert(key);
                    }
                    if let Some(texture) = self.textures.get(&key) {
                        ui.painter().image(
                            texture.id(),
                            rect,
                            Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                            Color32::WHITE,
                        );
                    } else {
                        ui.painter().rect_filled(rect, 0., Color32::WHITE);
                        if keep.contains(&key)
                            && render.is_none()
                            && self.pending.is_none()
                            && !self.failed.contains(&key)
                        {
                            render = Some(Job::Render(doc.clone(), index, key));
                            self.pending = Some(key);
                        }
                    }
                    ui.painter().text(
                        rect.center_bottom() + egui::vec2(0., 3.),
                        egui::Align2::CENTER_TOP,
                        index + 1,
                        egui::FontId::proportional(12.),
                        ui.visuals().weak_text_color(),
                    );
                }
                ui.allocate_space(egui::vec2(widest, offset));
                if let Some(page) = first {
                    self.page = page;
                }
            });
        self.textures.retain(|key, _| keep.contains(key));
        render
    }
}
